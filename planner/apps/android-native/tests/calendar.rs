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
        let sample = epoch("2026-12-17 12:30");
        assert_eq!(time::short_date(sample)?, "17.12.2026 в 12:30");
        assert!(time::heading_date(sample)?.starts_with("Чт, 17 декабря"));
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
        let mwf = Days([true, false, true, false, true, false, false]);
        assert_eq!(
            repeats(fri, mwf, 3, &[])?,
            ["2026-12-21 09:15", "2026-12-23 09:15", "2026-12-25 09:15"]
        );
        assert_eq!(
            repeats(
                fri,
                Days([false, false, false, false, false, false, true]),
                1,
                &[]
            )?,
            ["2026-12-20 09:15"]
        );
        assert_eq!(
            repeats(epoch("2026-03-07 11:20"), Interval(2), 2, &[])?,
            ["2026-03-09 11:20", "2026-03-11 11:20"]
        );
        assert!(repeats(fri, Days([false; 7]), 2, &[]).is_err());
        assert!(repeats(fri, Interval(0), 2, &[]).is_err());
        assert!(repeats(fri, Interval(91), 2, &[]).is_err());
        let feb = time::month(epoch("2028-02-29 15:00"))?;
        assert_eq!(feb.title, "Февраль 2028");
        assert_eq!((feb.offset, feb.days.len()), (1, 29));
        let jan = time::month(epoch("2028-01-31 00:00"))?;
        assert_eq!(jan.next, Some(epoch("2028-02-29 00:00")));
        assert_eq!(jan.previous, Some(epoch("2027-12-31 00:00")));
        let march = time::month(epoch("2026-03-31 00:00"))?;
        assert_eq!(march.previous, Some(epoch("2026-02-28 00:00")));
        assert_eq!(march.next, Some(epoch("2026-04-30 00:00")));
        assert_eq!(march.offset, 6);
        assert_eq!(march.days.len(), 31);
        assert!(march
            .days
            .windows(2)
            .all(|w| w[0].end_utc() == w[1].start_utc()));
        assert!(time::month(epoch("2000-01-01 00:00"))?.previous.is_none());
        assert!(time::month(epoch("2099-12-01 00:00"))?.next.is_none());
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

#[test]
fn calendar_event_uses_first_interval_then_deadline() {
    let block = planner_domain::TimeSpan::new(100, 2800).unwrap();
    assert_eq!(
        time::event_times(Some(block), Some(80)).unwrap(),
        (100000, 2800000)
    );
    assert_eq!(time::event_times(None, Some(80)).unwrap(), (80000, 1880000));
    assert!(time::event_times(None, None).is_err());
    assert!(time::event_times(None, Some(i64::MAX)).is_err());
}
