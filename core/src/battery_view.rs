//! The battery detail screen: the live reading, readable with USB unplugged.

// Same `Point`(i32)/`Size`(u32) screen arithmetic as `render`.
#![allow(clippy::cast_possible_wrap)]

use std::cell::Cell;
use std::convert::Infallible;
use std::rc::Rc;

use embedded_graphics::prelude::{Point, Primitive, Size};
use embedded_graphics::primitives::{PrimitiveStyle, Rectangle};
use embedded_graphics::Drawable;
use u8g2_fonts::types::{FontColor, HorizontalAlignment, VerticalPosition};

use crate::battery::{BatteryMonitor, ChargeState};
use crate::render::theme::{font, palette};
use crate::render::{FrameBuffer565, Widget};

const ROWS: u32 = 6;
const MARGIN: i32 = 8;

pub struct BatteryView {
    monitor: Rc<Cell<BatteryMonitor>>,
}

impl BatteryView {
    #[must_use]
    pub fn new(monitor: Rc<Cell<BatteryMonitor>>) -> Self {
        Self { monitor }
    }

    fn rows(&self) -> Vec<(&'static str, String)> {
        let monitor = self.monitor.get();
        let Some(r) = monitor.latest() else {
            return vec![("Battery", "no reading".to_string())];
        };
        let source = if r.estimated { "from voltage" } else { "gauge" };
        let power = match (r.external_power, r.charge) {
            (false, _) => "Battery",
            (true, ChargeState::Charging) => "USB, charging",
            (true, ChargeState::Done) => "USB, charged",
            (true, ChargeState::NotCharging) => "USB, not charging",
        };
        let off = monitor
            .display_off_average_ma()
            .map_or_else(|| "no data yet".to_string(), |(ma, n)| format!("{ma:+} mA avg of {n}"));
        vec![
            ("Level", format!("{}% ({source})", r.percent)),
            ("Voltage", format!("{}.{:03} V", r.voltage_mv / 1000, r.voltage_mv % 1000)),
            ("Current", format!("{:+} mA", r.current_ma)),
            ("Power", power.to_string()),
            ("Screen off", off),
            ("Full / design", format!("{} / {} mAh", r.full_mah, r.design_mah)),
        ]
    }
}

impl Widget for BatteryView {
    fn measure(&self, constraints: Size) -> Size {
        constraints
    }

    fn is_focusable(&self) -> bool {
        false
    }

    fn render(&self, area: Rectangle, target: &mut FrameBuffer565) -> Result<(), Infallible> {
        let height = area.size.height / ROWS;
        let mut y = area.top_left.y;
        for (label, value) in self.rows() {
            let mid = y + height as i32 / 2;
            let _ = font::username().render_aligned(
                label,
                Point::new(area.top_left.x + MARGIN, mid),
                VerticalPosition::Center,
                HorizontalAlignment::Left,
                FontColor::Transparent(palette::TEXT_SECONDARY),
                target,
            );
            let _ = font::username().render_aligned(
                value.as_str(),
                Point::new(area.top_left.x + area.size.width as i32 - MARGIN, mid),
                VerticalPosition::Center,
                HorizontalAlignment::Right,
                FontColor::Transparent(palette::TEXT_PRIMARY),
                target,
            );
            y += height as i32;
            Rectangle::new(Point::new(area.top_left.x, y - 1), Size::new(area.size.width, 1))
                .into_styled(PrimitiveStyle::with_fill(palette::DIVIDER))
                .draw(target)?;
        }
        Ok(())
    }
}
