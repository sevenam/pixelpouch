//! Pictures of the screen by Desktop Duplication: what the monitors show, from
//! the graphics card, and only when it changed.

use std::time::{Duration, Instant};

use ::windows::Win32::Foundation::HMODULE;
use ::windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use ::windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use ::windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION_ROTATE90, DXGI_MODE_ROTATION_ROTATE180,
    DXGI_MODE_ROTATION_ROTATE270, DXGI_SAMPLE_DESC,
};
use ::windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, IDXGIAdapter1,
    IDXGIFactory1, IDXGIOutput, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
};
use ::windows::Win32::Graphics::Gdi::HMONITOR;
use ::windows::core::{Interface as _, Result};
use image::RgbaImage;
use pixelpouch_capture::Rect;

use super::failed;
use crate::picture::{Turn, copy_turned};

/// How long to wait before looking for the monitors again, after they changed
/// or while Windows shows something of its own, such as the lock screen.
const RETRY: Duration = Duration::from_millis(250);
/// How long the first picture of a monitor may take.
const FIRST: u32 = 500;

pub struct Duplication {
    area: Rect,
    monitors: Vec<Monitor>,
    /// When to look for the monitors again, as one is lost.
    retry: Option<Instant>,
}

struct Monitor {
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    /// Holds what is copied from the graphics card.
    staging: ID3D11Texture2D,
    /// The part to copy, in the picture as it comes.
    from: D3D11_BOX,
    turn: Turn,
    /// Where it goes in the recording.
    to: Rect,
    is_new: bool,
}

impl Duplication {
    pub fn new(area: Rect) -> crate::Result<Self> {
        let monitors = find(area).map_err(failed("could not read the screen"))?;
        if monitors.is_empty() {
            return Err(crate::Error::RegionOutsideDesktop);
        }
        Ok(Self {
            area,
            monitors,
            retry: None,
        })
    }

    /// See [`crate::painted::Screen::update`]. While a monitor can't be read, it
    /// stays as it was.
    pub fn update(&mut self, image: &mut RgbaImage) -> bool {
        if let Some(at) = self.retry {
            if Instant::now() < at {
                return false;
            }
            // The old ones must be gone before there can be new ones.
            self.monitors.clear();
            match find(self.area) {
                Ok(monitors) if !monitors.is_empty() => {
                    tracing::info!("the screen can be read again");
                    self.monitors = monitors;
                    self.retry = None;
                }
                _ => {
                    self.retry = Some(Instant::now() + RETRY);
                    return false;
                }
            }
        }
        let mut changed = false;
        for monitor in &mut self.monitors {
            match monitor.update(image) {
                Ok(new) => changed |= new,
                Err(e) => {
                    tracing::info!(error = %e, "the screen can't be read for now");
                    self.retry = Some(Instant::now() + RETRY);
                    break;
                }
            }
        }
        changed
    }
}

impl Monitor {
    /// `None` if the output isn't in the area.
    fn new(adapter: &IDXGIAdapter1, output: &IDXGIOutput, area: Rect) -> Result<Option<Self>> {
        // SAFETY: only reads the description.
        let desc = unsafe { output.GetDesc() }?;
        let at = desc.DesktopCoordinates;
        let bounds = Rect::new(
            at.left,
            at.top,
            at.right.abs_diff(at.left),
            at.bottom.abs_diff(at.top),
        );
        let part = bounds.intersection(&area);
        let Some(part) = part.filter(|_| desc.AttachedToDesktop.as_bool()) else {
            return Ok(None);
        };
        debug_assert_ne!(desc.Monitor, HMONITOR::default());
        let (device, context) = device(adapter)?;
        // SAFETY: the device belongs to the adapter of the output.
        let duplication = unsafe { output.cast::<IDXGIOutput1>()?.DuplicateOutput(&device) }?;
        // SAFETY: only reads the description.
        let turn = match unsafe { duplication.GetDesc() }.Rotation {
            DXGI_MODE_ROTATION_ROTATE90 => Turn::Quarter,
            DXGI_MODE_ROTATION_ROTATE180 => Turn::Half,
            DXGI_MODE_ROTATION_ROTATE270 => Turn::ThreeQuarters,
            _ => Turn::None,
        };
        let from = turn.unturned(
            part.relative_to(bounds.origin()),
            bounds.width,
            bounds.height,
        );
        let staging = staging(&device, from)?;
        let (left, top) = (from.x.cast_unsigned(), from.y.cast_unsigned());
        Ok(Some(Self {
            context,
            duplication,
            staging,
            from: D3D11_BOX {
                left,
                top,
                front: 0,
                right: left + from.width,
                bottom: top + from.height,
                back: 1,
            },
            turn,
            to: part.relative_to(area.origin()),
            is_new: true,
        }))
    }

    fn update(&mut self, image: &mut RgbaImage) -> Result<bool> {
        let deadline = Instant::now() + Duration::from_millis(FIRST.into());
        loop {
            let wait = if self.is_new { FIRST } else { 0 };
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<IDXGIResource> = None;
            // SAFETY: both live until the call returns.
            let result = unsafe {
                self.duplication
                    .AcquireNextFrame(wait, &raw mut info, &raw mut resource)
            };
            match result {
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(false),
                other => other?,
            }
            // Otherwise only the mouse cursor changed. The very first picture
            // can come without the screen in it.
            let has_picture = info.LastPresentTime != 0;
            let late = self.is_new && Instant::now() >= deadline;
            let copied = match resource {
                Some(resource) if has_picture || late => self.copy(&resource),
                _ => Ok(()),
            };
            // SAFETY: there is a frame, and it is no longer used.
            unsafe { self.duplication.ReleaseFrame() }?;
            copied?;
            if has_picture || late {
                self.is_new = false;
                self.read(image)?;
                return Ok(true);
            }
            if !self.is_new {
                return Ok(false);
            }
        }
    }

    /// Has the graphics card copy the part that is recorded.
    fn copy(&self, resource: &IDXGIResource) -> Result<()> {
        let texture: ID3D11Texture2D = resource.cast()?;
        // SAFETY: both textures belong to this device and have the same format,
        // and the box is as large as `staging`.
        unsafe {
            self.context.CopySubresourceRegion(
                &self.staging,
                0,
                0,
                0,
                0,
                &texture,
                0,
                Some(&raw const self.from),
            );
        }
        Ok(())
    }

    /// Puts what was copied into the picture of the recording.
    fn read(&self, image: &mut RgbaImage) -> Result<()> {
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: a staging texture can be read, and is unmapped below.
        unsafe {
            self.context
                .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&raw mut mapped))
        }?;
        let (width, height) = (
            (self.from.right - self.from.left) as usize,
            (self.from.bottom - self.from.top) as usize,
        );
        let pitch = mapped.RowPitch as usize;
        // The last row can be shorter.
        let length = pitch * (height - 1) + width * 4;
        // SAFETY: that much is mapped, until it is unmapped below.
        let bgra = unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), length) };
        copy_turned(bgra, pitch, self.turn, image, self.to);
        // SAFETY: it was mapped above, and `bgra` is no longer used.
        unsafe { self.context.Unmap(&self.staging, 0) };
        Ok(())
    }
}

/// The monitors that show part of the area.
fn find(area: Rect) -> Result<Vec<Monitor>> {
    let mut found = Vec::new();
    // SAFETY: has no conditions.
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }?;
    // SAFETY: gives an error past the last one, here and below.
    for adapter in (0..).map_while(|i| unsafe { factory.EnumAdapters1(i) }.ok()) {
        for output in (0..).map_while(|i| unsafe { adapter.EnumOutputs(i) }.ok()) {
            found.extend(Monitor::new(&adapter, &output, area)?);
        }
    }
    Ok(found)
}

fn device(adapter: &IDXGIAdapter1) -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let (mut device, mut context) = (None, None);
    // SAFETY: the pointers are to variables that live until it returns.
    unsafe {
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&raw mut device),
            None,
            Some(&raw mut context),
        )
    }?;
    device
        .zip(context)
        .ok_or_else(::windows::core::Error::empty)
}

fn staging(device: &ID3D11Device, size: Rect) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: size.width,
        Height: size.height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0.cast_unsigned(),
        ..Default::default()
    };
    let mut texture = None;
    // SAFETY: the pointers are to variables that live until it returns.
    unsafe { device.CreateTexture2D(&raw const desc, None, Some(&raw mut texture)) }?;
    texture.ok_or_else(::windows::core::Error::empty)
}
