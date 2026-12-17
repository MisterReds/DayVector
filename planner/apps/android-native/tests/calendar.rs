#![cfg(target_os = "linux")]
// Run each timezone in a child. libc TZ state must not leak across test threads.
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
#[path = "../src/time.rs"]
mod time;

#[test]
fn neighboring_calendar_days() -> Result<()> {
    if let Ok(zone) = std::env::var("DAYVECTOR_CALENDAR_TEST") {
        assert_eq!(std::env::var("TZ")?, zone);
        let epoch = |v: &str| time::parse(v).unwrap().unwrap();
        let cases = if zone == "America/New_York" {
            assert!(time::parse("2026-03-08 02:30").is_err());
            vec![
                ("2026-03-08", "2026-03-09", 23),
                ("2026-11-01", "2026-11-02", 25),
            ]
        } else {
            assert!(time::parse("2026-02-29 09:00").is_err());
            assert_eq!(
                time::day_label(epoch("2026-12-17 12:30"))?,
                "17 декабря 2026, четверг"
            );
            vec![
                ("2028-02-29", "2028-03-01", 24),
                ("2026-12-31", "2027-01-01", 24),
            ]
        };
        for (date, next, hours) in cases {
            let d = time::day(epoch(&format!("{date} 09:00")))?;
            let week = time::week(d.start_utc())?;
            assert_eq!(week.len(), 7);
            assert_eq!(time::local(week[0].start_utc())?.tm_wday, 1);
            assert!(week.contains(&d));
            assert_eq!(
                week[6].end_utc() - week[0].start_utc(),
                (144 + hours) * 3600
            );
            assert_eq!(time::format(d.start_utc())?, format!("{date} 00:00"));
            assert_eq!(time::clock(d.end_utc())?, "00:00");
            assert_eq!(time::format(d.end_utc())?, format!("{next} 00:00"));
            assert_eq!(d.end_utc() - d.start_utc(), hours * 3600);
            assert_eq!(time::day(d.end_utc() - 1)?, d);
            assert_eq!(time::day(d.start_utc() - 1)?.end_utc(), d.start_utc());
            assert_eq!(time::day(d.end_utc())?.start_utc(), d.end_utc());
        }
        use time::{repeats, Cadence::*};
        let fri = epoch("2026-12-18 09:15");
        assert_eq!(
            repeats(fri, Weekdays, 2, &[epoch("2026-12-21 09:15")])?,
            ["2026-12-22 09:15", "2026-12-23 09:15"]
        );
        assert_eq!(
            repeats(fri, Weekly, 2, &[])?,
            ["2026-12-25 09:15", "2027-01-01 09:15"]
        );
        assert_eq!(
            repeats(epoch("2028-02-28 09:00"), Daily, 1, &[])?,
            ["2028-02-29 09:00"]
        );
        assert_eq!(
            repeats(epoch("2026-03-07 09:00"), Daily, 1, &[])?,
            ["2026-03-08 09:00"]
        );
        if zone == "America/New_York" {
            assert!(repeats(epoch("2026-03-06 02:30"), Daily, 3, &[]).is_err());
        }
        assert!(repeats(fri, Daily, 0, &[]).is_err());
        assert!(repeats(fri, Daily, 15, &[fri]).is_err());
        assert!(repeats(epoch("2099-12-31 09:00"), Daily, 1, &[]).is_err());
        assert!(time::now() > 0);
        return Ok(());
    }
    for zone in ["Asia/Sakhalin", "America/New_York"] {
        let status = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", "neighboring_calendar_days"])
            .env("TZ", zone)
            .env("DAYVECTOR_CALENDAR_TEST", zone)
            .status()?;
        assert!(status.success(), "calendar test failed for {zone}");
    }
    Ok(())
}
