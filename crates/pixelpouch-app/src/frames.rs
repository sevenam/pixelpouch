//! Frames of the main window while it is out of sight on Wayland.
//!
//! Captures and recordings are driven from the UI of the main window, as only
//! that can open and close the windows they need. On Wayland a window is told by
//! the desktop when to paint, which it isn't while it is minimized or covered,
//! as it is during a capture. eframe then only runs `App::logic`. So this makes
//! up the event that is missing, when the app asks for it.
//!
//! With OpenGL such a frame must not be painted, as that waits for the desktop to
//! show the one before, which may be never. eframe runs the UI without painting
//! if the window is covered but another one isn't. That other one is a window
//! that never appears, as Wayland only shows windows with a picture and this one
//! never gets to paint. GNOME lists it beside the main window, though, so it is
//! only there if there is no Vulkan.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use eframe::egui::{Context, ViewportBuilder, ViewportCommand, ViewportId};
use eframe::egui_wgpu::SurfaceConfig;
use eframe::wgpu::{Backend, PresentMode};
use eframe::{AppCreator, NativeOptions, UserEvent};
use winit::application::ApplicationHandler;
use winit::event::{DeviceEvent, DeviceId, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::WindowId;

/// Whether the UI is to run although the window isn't seen.
static WANTED: AtomicBool = AtomicBool::new(false);
/// Whether painting can wait for the desktop.
static PAINTING_WAITS: AtomicBool = AtomicBool::new(false);
/// The time between such frames.
const PACE: Duration = Duration::from_millis(30);

/// When to paint: when the desktop says so (see `Window::pre_present_notify`),
/// without the graphics driver waiting for it as well.
const SURFACE: SurfaceConfig = SurfaceConfig {
    present_mode: PresentMode::AutoNoVsync,
    ..SurfaceConfig::HIGH_THROUGHPUT
};

/// Asks for another frame of the main window, seen or not.
pub fn request(ctx: &Context) {
    WANTED.store(true, Ordering::Relaxed);
    if !PAINTING_WAITS.load(Ordering::Relaxed) {
        ctx.send_viewport_cmd(ViewportCommand::RequestPaintWhileHidden);
    }
}

/// Opens the window that never appears, if it is needed. Has to be called in
/// every frame of the main window, before any other window is shown.
pub fn keep_going(ctx: &Context) {
    if !PAINTING_WAITS.load(Ordering::Relaxed) {
        return;
    }
    ctx.show_viewport_deferred(
        ViewportId::from_hash_of("frames"),
        ViewportBuilder::default().with_title(pixelpouch_core::APP_NAME),
        |_, _| {},
    );
}

/// Like [`eframe::run_native`].
pub fn run(name: &str, mut options: NativeOptions, create: AppCreator<'_>) -> eframe::Result {
    options.wgpu_options.surface = SURFACE;
    let event_loop = EventLoop::<UserEvent>::with_user_event().build()?;
    let created = Cell::new(false);
    let create: AppCreator<'_> = Box::new(|cc| {
        if let Some(state) = &cc.wgpu_render_state {
            let waits = state.adapter.get_info().backend == Backend::Gl;
            PAINTING_WAITS.store(waits, Ordering::Relaxed);
        }
        let app = create(cc);
        created.set(app.is_ok());
        app
    });
    let mut app = Frames {
        app: eframe::create_native(name, options, create, &event_loop),
        main: None,
        unseen: None,
        covered: false,
        last: None,
    };
    event_loop.run_app(&mut app)?;
    drop(app);
    if created.get() {
        Ok(())
    } else {
        // eframe has logged the reason, and keeps it to itself.
        Err(eframe::Error::AppCreation(
            "the window could not be opened".into(),
        ))
    }
}

struct Frames<A> {
    app: A,
    /// The first window there was.
    main: Option<WindowId>,
    /// The second one, which is the one of [`keep_going`].
    unseen: Option<WindowId>,
    /// Whether eframe takes the main window for covered.
    covered: bool,
    /// When it last got a frame from here.
    last: Option<Instant>,
}

impl<A: ApplicationHandler<UserEvent>> ApplicationHandler<UserEvent> for Frames<A> {
    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let main = *self.main.get_or_insert(id);
        let is_frame = event == WindowEvent::RedrawRequested;
        let waits = PAINTING_WAITS.load(Ordering::Relaxed);
        if waits && id != main && *self.unseen.get_or_insert(id) == id && is_frame {
            return;
        }
        if id == main && is_frame && std::mem::take(&mut self.covered) {
            let seen = WindowEvent::Occluded(false);
            self.app.window_event(event_loop, id, seen);
        }
        self.app.window_event(event_loop, id, event);
        if id == main && is_frame {
            // The desktop sees to them.
            WANTED.store(false, Ordering::Relaxed);
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.app.about_to_wait(event_loop);
        let Some(main) = self.main.filter(|_| WANTED.load(Ordering::Relaxed)) else {
            return;
        };
        let now = Instant::now();
        let next = self.last.map_or(now, |last| last + PACE);
        if next <= now {
            self.last = Some(now);
            WANTED.store(false, Ordering::Relaxed);
            if PAINTING_WAITS.load(Ordering::Relaxed) {
                self.covered = true;
                self.app
                    .window_event(event_loop, main, WindowEvent::Occluded(true));
            }
            self.app
                .window_event(event_loop, main, WindowEvent::RedrawRequested);
        }
        if WANTED.load(Ordering::Relaxed) {
            let next = next.max(now + PACE);
            let next = match event_loop.control_flow() {
                ControlFlow::WaitUntil(other) => next.min(other),
                _ => next,
            };
            event_loop.set_control_flow(ControlFlow::WaitUntil(next));
        }
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        self.app.resumed(event_loop);
    }

    fn suspended(&mut self, event_loop: &ActiveEventLoop) {
        self.app.suspended(event_loop);
    }

    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
        self.app.new_events(event_loop, cause);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        self.app.user_event(event_loop, event);
    }

    fn device_event(&mut self, event_loop: &ActiveEventLoop, id: DeviceId, event: DeviceEvent) {
        self.app.device_event(event_loop, id, event);
    }

    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        self.app.exiting(event_loop);
    }

    fn memory_warning(&mut self, event_loop: &ActiveEventLoop) {
        self.app.memory_warning(event_loop);
    }
}
