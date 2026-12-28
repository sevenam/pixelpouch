//! The last selected area, to capture it again without selecting it.

use pixelpouch_capture::{MonitorInfo, Rect};
use pixelpouch_core::settings::{LastRegion, ScreenArea, ScreenPart};

/// `area` as it is remembered, selected on these monitors.
pub fn remember<'a>(area: Rect, monitors: impl IntoIterator<Item = &'a MonitorInfo>) -> LastRegion {
    let mut parts: Vec<ScreenPart> = monitors
        .into_iter()
        .filter_map(|m| {
            Some(ScreenPart {
                monitor: m.name.clone(),
                area: to_settings(m.bounds.intersection(&area)?),
            })
        })
        .collect();
    // The system may list the monitors in another order next time.
    parts.sort_by(|a, b| {
        let key = |p: &ScreenPart| (p.area.x, p.area.y);
        key(a).cmp(&key(b)).then_with(|| a.monitor.cmp(&b.monitor))
    });
    LastRegion {
        area: to_settings(area),
        parts,
    }
}

/// Where the remembered area is, if it still shows the same parts of the same
/// monitors. Something else would be captured if one of them is gone, or was
/// moved or made smaller so that the area isn't on it any more.
pub fn find<'a>(
    last: &LastRegion,
    monitors: impl IntoIterator<Item = &'a MonitorInfo>,
) -> Option<Rect> {
    let ScreenArea {
        x,
        y,
        width,
        height,
    } = last.area;
    let area = Rect::new(x, y, width, height);
    let now = remember(area, monitors);
    (!now.parts.is_empty() && now == *last).then_some(area)
}

fn to_settings(r: Rect) -> ScreenArea {
    ScreenArea {
        x: r.x,
        y: r.y,
        width: r.width,
        height: r.height,
    }
}

#[cfg(test)]
mod tests {
    use pixelpouch_capture::{MonitorId, Size};

    use super::*;

    fn monitor(name: &str, bounds: Rect) -> MonitorInfo {
        MonitorInfo {
            id: MonitorId(1),
            name: name.to_owned(),
            bounds,
            pixel_size: bounds.size(),
            scale_factor: 1.0,
            is_primary: false,
        }
    }

    fn two() -> [MonitorInfo; 2] {
        [
            monitor("left", Rect::new(-1920, 200, 1920, 1080)),
            monitor("main", Rect::new(0, 0, 2560, 1440)),
        ]
    }

    #[test]
    fn found_while_its_monitors_stay_the_same() {
        // On one, on the other, and over both with a corner on neither.
        for area in [
            Rect::new(100, 50, 300, 200),
            Rect::new(-900, 300, 300, 200),
            Rect::new(-100, 100, 300, 200),
        ] {
            let mut monitors = two();
            let last = remember(area, &monitors);
            assert_eq!(find(&last, &monitors), Some(area));
            monitors.reverse();
            assert_eq!(find(&last, &monitors), Some(area), "in another order");
        }
    }

    #[test]
    fn a_change_elsewhere_does_not_matter() {
        let area = Rect::new(100, 50, 300, 200);
        let last = remember(area, &two());
        let [_, mut main] = two();
        assert_eq!(find(&last, [&main]), Some(area), "the other one is gone");
        main.bounds = Rect::new(0, 0, 1920, 1080);
        assert_eq!(find(&last, [&main]), Some(area), "it still fits");
        main.pixel_size = Size::new(3840, 2160);
        main.scale_factor = 2.0;
        assert_eq!(find(&last, [&main]), Some(area), "at another scale");
    }

    #[test]
    fn not_found_once_it_would_show_something_else() {
        let [left, main] = two();
        let last = remember(Rect::new(-900, 300, 300, 200), &two());
        assert_eq!(find(&last, [&main]), None, "its monitor is gone");
        let moved = monitor("left", Rect::new(2560, 0, 1920, 1080));
        assert_eq!(find(&last, [&moved, &main]), None, "it is elsewhere");
        let other = monitor("other", left.bounds);
        assert_eq!(find(&last, [&other, &main]), None, "another is there");

        let last = remember(Rect::new(2000, 1000, 500, 400), &two());
        let small = monitor("main", Rect::new(0, 0, 2200, 1080));
        assert_eq!(find(&last, [&left, &small]), None, "partly off screen");

        let last = remember(Rect::new(-100, 300, 300, 200), &two());
        assert_eq!(find(&last, [&main]), None, "half of it is gone");
    }

    #[test]
    fn an_area_on_no_monitor_is_never_found() {
        let last = remember(Rect::new(9000, 9000, 10, 10), &two());
        assert_eq!(find(&last, &two()), None);
    }
}
