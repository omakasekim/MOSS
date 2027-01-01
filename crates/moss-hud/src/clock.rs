//! The time of day where the user is.

const DAYS: [&str; 7] = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];
const MONTHS: [&str; 12] = [
    "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
];

/// The present time in the local time zone, such as `SAT 02 JAN 12:30`.
#[cfg(target_os = "linux")]
pub fn now() -> String {
    // SAFETY: the structure is plain data that the call fills in, and both pointers are valid
    // for it. It reads the environment, which this program never changes.
    let local = unsafe {
        let seconds = libc::time(std::ptr::null_mut());
        let mut local = std::mem::zeroed::<libc::tm>();
        if libc::localtime_r(&seconds, &mut local).is_null() {
            return String::new();
        }
        local
    };
    format(
        local.tm_wday,
        local.tm_mday,
        local.tm_mon,
        local.tm_hour,
        local.tm_min,
    )
}

fn format(weekday: i32, day: i32, month: i32, hour: i32, minute: i32) -> String {
    let name = |names: &[&'static str], index: i32| {
        let index = usize::try_from(index).ok()?;
        names.get(index).copied()
    };
    match (name(&DAYS, weekday), name(&MONTHS, month)) {
        (Some(weekday), Some(month)) => {
            format!("{weekday} {day:02} {month} {hour:02}:{minute:02}")
        }
        _ => format!("{hour:02}:{minute:02}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_time_is_written_out() {
        assert_eq!(format(6, 2, 0, 9, 5), "SAT 02 JAN 09:05");
        assert_eq!(format(0, 31, 11, 23, 59), "SUN 31 DEC 23:59");
        assert_eq!(format(9, 1, 1, 1, 1), "01:01");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn there_is_a_time() {
        let now = now();
        assert_eq!(now.len(), "SAT 02 JAN 09:05".len(), "{now}");
    }
}
