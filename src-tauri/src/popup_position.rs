/// Keep a physical window axis inside the monitor work area, with a scaled inset.
pub fn constrain_axis(position: i32, window_size: u32, area_start: i32, area_size: u32, inset: u32) -> i32 {
    let lower = i64::from(area_start) + i64::from(inset);
    let upper = (i64::from(area_start) + i64::from(area_size) - i64::from(window_size) - i64::from(inset)).max(lower);
    i64::from(position).clamp(lower, upper).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_bottom_stays_above_taskbar_with_gap() {
        let y = constrain_axis(1038, 250, 0, 1040, 12);
        assert_eq!(y, 778);
        assert_eq!(y + 250, 1040 - 12);
    }

    #[test]
    fn secondary_monitor_with_negative_origin_keeps_all_edges_visible() {
        assert_eq!(constrain_axis(-2100, 350, -1920, 1920, 12), -1908);
        assert_eq!(constrain_axis(-100, 350, -1920, 1920, 12), -362);
        assert_eq!(constrain_axis(-1200, 250, -1080, 1040, 12), -1068);
    }

    #[test]
    fn high_dpi_uses_physical_window_size_and_scaled_gap() {
        let y = constrain_axis(1550, 375, 0, 1560, 18);
        assert_eq!(y + 375 + 18, 1560);
        assert_eq!(constrain_axis(400, 375, 0, 1560, 18), 400);
    }
}
