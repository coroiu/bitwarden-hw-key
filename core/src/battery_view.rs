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

    fn shows_battery_detail(&self) -> bool {
        true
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::battery::BatteryReading;

    fn view(reading: Option<BatteryReading>) -> BatteryView {
        let mut monitor = BatteryMonitor::default();
        monitor.record(reading, false);
        BatteryView::new(Rc::new(Cell::new(monitor)))
    }

    const READING: BatteryReading = BatteryReading {
        sample: 1,
        percent: 57,
        estimated: true,
        voltage_mv: 3905,
        current_ma: -124,
        external_power: false,
        charge: ChargeState::NotCharging,
        design_mah: 3000,
        full_mah: 3000,
    };

    #[test]
    fn rows_say_where_the_level_comes_from_and_keep_the_current_sign() {
        let rows = view(Some(READING)).rows();
        assert_eq!(rows.len(), ROWS as usize);
        assert_eq!(rows[0].1, "57% (from voltage)");
        assert_eq!(rows[1].1, "3.905 V");
        assert_eq!(rows[2].1, "-124 mA");
        assert_eq!(rows[3].1, "Battery");
        assert_eq!(rows[4].1, "no data yet");
    }

    #[test]
    fn without_a_reading_there_is_one_row_saying_so() {
        assert_eq!(view(None).rows(), vec![("Battery", "no reading".to_string())]);
    }

    #[test]
    fn renders_values_inside_its_area() {
        let mut fb = FrameBuffer565::new(320, 170);
        let area = Rectangle::new(Point::new(0, 16), Size::new(320, 136));
        view(Some(READING)).render(area, &mut fb).unwrap();
        assert!(fb.pixels().any(|p| p.1 == palette::TEXT_PRIMARY));
        assert!(fb.pixels().all(|p| area.contains(p.0) || p.1 == Default::default()), "drew outside its area");
    }
}
