//! Battery and idle-sleep settings from `pmset`, parsed by pure functions.

use crate::runner::Cmd;
use roam_core::platform::Battery;

pub const PMSET: &str = "/usr/bin/pmset";

/// `pmset -g batt`: the power source and the battery charge.
pub fn battery_cmd() -> Cmd {
    Cmd::new(PMSET, ["-g", "batt"])
}

/// `pmset -g custom`: the settings per power source.
pub fn settings_cmd() -> Cmd {
    Cmd::new(PMSET, ["-g", "custom"])
}

/// `pmset -g`: the settings in use for the current power source.
pub fn live_settings_cmd() -> Cmd {
    Cmd::new(PMSET, ["-g"])
}

/// Parse `pmset -g batt`. `None` when no internal battery is listed (a
/// desktop, with or without a UPS).
pub fn parse_battery(output: &str) -> Option<Battery> {
    let on_ac = output
        .lines()
        .find(|l| l.contains("drawing from"))
        .is_some_and(|l| l.contains("'AC Power'"));
    let line = output.lines().find(|l| l.contains("InternalBattery"))?;
    let before = &line[..line.find('%')?];
    let digits = before
        .rfind(|c: char| !c.is_ascii_digit())
        .map_or(before, |i| &before[i + 1..]);
    let percent: u32 = digits.parse().ok()?;
    Some(Battery {
        percent: percent.min(100) as u8,
        on_ac,
    })
}

/// Minutes of idle before the system sleeps (0 for never), from the
/// `AC Power:` section of `pmset -g custom`. See [`effective_idle_sleep`].
pub fn parse_ac_idle_sleep(output: &str) -> Option<u32> {
    let mut in_ac = false;
    let (mut sleep, mut display) = (None, None);
    for line in output.lines() {
        if !line.starts_with(char::is_whitespace) && line.trim_end().ends_with(':') {
            in_ac = line.trim() == "AC Power:";
        } else if in_ac {
            sleep = sleep.or_else(|| setting(line, "sleep"));
            display = display.or_else(|| setting(line, "displaysleep"));
        }
    }
    effective_idle_sleep(sleep, display)
}

/// The same from `pmset -g`, for the power source in use now.
pub fn parse_live_idle_sleep(output: &str) -> Option<u32> {
    effective_idle_sleep(
        output.lines().find_map(|l| setting(l, "sleep")),
        output.lines().find_map(|l| setting(l, "displaysleep")),
    )
}

/// powerd holds "prevent sleep while display is on", so the system sleeps
/// only once the display is off: never when `displaysleep` is 0 (seen on a
/// Mac mini with `sleep 1`, `displaysleep 0` that had not slept for weeks),
/// otherwise after the longer of the two timers.
pub fn effective_idle_sleep(sleep: Option<u32>, display: Option<u32>) -> Option<u32> {
    match (sleep?, display) {
        (0, _) | (_, Some(0)) => Some(0),
        (sleep, Some(display)) => Some(sleep.max(display)),
        (sleep, None) => Some(sleep),
    }
}

/// ` sleep                1 (sleep prevented by powerd)` → 1 for `sleep`.
/// The first word must be `name` exactly (`sleep` is not `displaysleep`).
fn setting(line: &str, name: &str) -> Option<u32> {
    let mut words = line.split_whitespace();
    if words.next()? != name {
        return None;
    }
    words.next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Captured on a MacBook (macOS 26).
    const BATT_DISCHARGING: &str = "Now drawing from 'Battery Power'\n -InternalBattery-0 (id=35061859)\t52%; discharging; 4:01 remaining present: true\n";
    const BATT_CHARGING: &str = "Now drawing from 'AC Power'\n -InternalBattery-0 (id=35061859)\t100%; charged; 0:00 remaining present: true\n";
    const BATT_DESKTOP: &str = "Now drawing from 'AC Power'\n";
    const BATT_UPS: &str =
        "Now drawing from 'AC Power'\n -CP1500 (id=1234)\t100%; charging present: true\n";

    #[test]
    fn battery() {
        assert_eq!(
            parse_battery(BATT_DISCHARGING),
            Some(Battery {
                percent: 52,
                on_ac: false
            })
        );
        assert_eq!(
            parse_battery(BATT_CHARGING),
            Some(Battery {
                percent: 100,
                on_ac: true
            })
        );
        assert_eq!(parse_battery(BATT_DESKTOP), None);
        assert_eq!(parse_battery(BATT_UPS), None);
        assert_eq!(parse_battery(""), None);
        assert_eq!(parse_battery(" -InternalBattery-0 (id=1)\t%; x"), None);
        assert_eq!(
            parse_battery(" -InternalBattery-0 (id=1)\t7%; (no estimate)"),
            Some(Battery {
                percent: 7,
                on_ac: false
            })
        );
    }

    const CUSTOM: &str = "Battery Power:\n Sleep On Power Button 1\n lowpowermode         1\n standby              1\n displaysleep         2\n sleep                1\n lessbright           1\n disksleep            10\nAC Power:\n Sleep On Power Button 1\n lowpowermode         0\n displaysleep         10\n womp                 1\n networkoversleep     0\n sleep                15\n tcpkeepalive         1\n disksleep            10\n";

    const LIVE: &str = "System-wide power settings:\nCurrently in use:\n standby              1\n Sleep On Power Button 1\n hibernatefile        /var/vm/sleepimage\n disksleep            10\n sleep                1 (sleep prevented by caffeinate, powerd)\n hibernatemode        3\n displaysleep         2 (display sleep prevented by caffeinate)\n";

    #[test]
    fn idle_sleep() {
        assert_eq!(parse_ac_idle_sleep(CUSTOM), Some(15));
        let desktop = "AC Power:\n displaysleep         10\n sleep                0\n";
        assert_eq!(parse_ac_idle_sleep(desktop), Some(0));
        // The Mac mini of the first real-machine test: never sleeps.
        let mini = "AC Power:\n displaysleep         0\n sleep                1\n";
        assert_eq!(parse_ac_idle_sleep(mini), Some(0));
        // The laptop on AC: sleep 1 but the display stays on for 10.
        let laptop = "Battery Power:\n displaysleep         2\n sleep                1\nAC Power:\n displaysleep         10\n sleep                1\n";
        assert_eq!(parse_ac_idle_sleep(laptop), Some(10));
        let battery_only = "Battery Power:\n sleep                1\n";
        assert_eq!(parse_ac_idle_sleep(battery_only), None);
        assert_eq!(parse_ac_idle_sleep(""), None);
        assert_eq!(parse_ac_idle_sleep(LIVE), None);

        // sleep 1, displaysleep 2.
        assert_eq!(parse_live_idle_sleep(LIVE), Some(2));
        assert_eq!(effective_idle_sleep(None, Some(0)), None);
        assert_eq!(effective_idle_sleep(Some(5), None), Some(5));
        assert_eq!(
            parse_live_idle_sleep(" displaysleep 2\n disksleep 10\n"),
            None
        );
    }

    #[test]
    fn commands() {
        assert_eq!(battery_cmd().display(), "/usr/bin/pmset -g batt");
        assert_eq!(settings_cmd().display(), "/usr/bin/pmset -g custom");
        assert_eq!(live_settings_cmd().display(), "/usr/bin/pmset -g");
    }
}
