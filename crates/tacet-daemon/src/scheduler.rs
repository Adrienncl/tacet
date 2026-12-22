//! Declarative 5-field UTC cron schedules, config loading and health summary.

use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;
use tacet_store::{Store, StoreError};

use crate::config::SessionLimits;
use crate::error::DaemonError;
use crate::health::SchedulerHealth;

const MONTH_NAMES: [(&str, u32); 12] = [
    ("JAN", 1),
    ("FEB", 2),
    ("MAR", 3),
    ("APR", 4),
    ("MAY", 5),
    ("JUN", 6),
    ("JUL", 7),
    ("AUG", 8),
    ("SEP", 9),
    ("OCT", 10),
    ("NOV", 11),
    ("DEC", 12),
];

const WEEKDAY_NAMES: [(&str, u32); 7] = [
    ("SUN", 0),
    ("MON", 1),
    ("TUE", 2),
    ("WED", 3),
    ("THU", 4),
    ("FRI", 5),
    ("SAT", 6),
];

/// Parsed 5-field UTC cron expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronSchedule {
    minutes: [bool; 60],
    hours: [bool; 24],
    days_of_month: [bool; 32],
    months: [bool; 13],
    days_of_week: [bool; 7],
    dom_star: bool,
    dow_star: bool,
}

/// One validated schedule entry loaded from the schedules JSON file.
#[derive(Clone)]
pub struct ScheduleJob {
    pub id: String,
    pub session_id: String,
    pub prompt: String,
    pub enabled: bool,
    /// Trimmed raw 5-field cron expression as configured by the operator.
    pub expression: String,
    pub schedule: CronSchedule,
}

impl CronSchedule {
    /// Parses a 5-field cron expression (`minute hour day-of-month month day-of-week`).
    pub fn parse(expression: &str) -> Result<Self, String> {
        let fields: Vec<&str> = expression.split_whitespace().collect();
        if fields.len() != 5 {
            return Err(format!("expected 5 cron fields, found {}", fields.len()));
        }
        let (minutes, _) = parse_cron_field(fields[0], 0, 59, &[], "minute")?;
        let (hours, _) = parse_cron_field(fields[1], 0, 23, &[], "hour")?;
        let (days, dom_star) = parse_cron_field(fields[2], 1, 31, &[], "day-of-month")?;
        let (months, _) = parse_cron_field(fields[3], 1, 12, &MONTH_NAMES, "month")?;
        let (weekdays, dow_star) =
            parse_cron_field(fields[4], 0, 7, &WEEKDAY_NAMES, "day-of-week")?;

        let mut schedule = Self {
            minutes: [false; 60],
            hours: [false; 24],
            days_of_month: [false; 32],
            months: [false; 13],
            days_of_week: [false; 7],
            dom_star,
            dow_star,
        };
        for minute in minutes {
            schedule.minutes[minute as usize] = true;
        }
        for hour in hours {
            schedule.hours[hour as usize] = true;
        }
        for day in days {
            schedule.days_of_month[day as usize] = true;
        }
        for month in months {
            schedule.months[month as usize] = true;
        }
        for weekday in weekdays {
            let normalized = if weekday == 7 { 0 } else { weekday };
            schedule.days_of_week[normalized as usize] = true;
        }
        Ok(schedule)
    }

    /// Returns the first matching UTC minute strictly after `after_unix`.
    pub fn next_after(&self, after_unix: i64) -> Option<i64> {
        let start_ts = after_unix.div_euclid(60).checked_add(1)?.checked_mul(60)?;
        let start_day = start_ts.div_euclid(86400);
        let start_secs = start_ts.rem_euclid(86400);
        let start_hour = (start_secs / 3600) as u32;
        let start_minute = ((start_secs % 3600) / 60) as u32;

        for day_offset in 0..=(366 * 10) {
            let day = start_day.checked_add(day_offset)?;
            let (_, month, day_of_month) = civil_from_days(day);
            if !self.months[month as usize] {
                continue;
            }
            let weekday = weekday_from_days(day);
            if !self.matches_date(month, day_of_month, weekday) {
                continue;
            }
            let hour_start = if day_offset == 0 { start_hour } else { 0 };
            for hour in hour_start..24 {
                if !self.hours[hour as usize] {
                    continue;
                }
                let minute_start = if day_offset == 0 && hour == start_hour {
                    start_minute
                } else {
                    0
                };
                for minute in minute_start..60 {
                    if !self.minutes[minute as usize] {
                        continue;
                    }
                    let candidate = day
                        .checked_mul(86400)?
                        .checked_add(i64::from(hour) * 3600)?
                        .checked_add(i64::from(minute) * 60)?;
                    if candidate >= start_ts {
                        return Some(candidate);
                    }
                }
            }
        }
        None
    }

    fn matches_date(&self, month: u32, day_of_month: u32, weekday: u32) -> bool {
        if !self.months[month as usize] {
            return false;
        }
        let dom_ok = self.days_of_month[day_of_month as usize];
        let dow_ok = self.days_of_week[weekday as usize];
        if self.dom_star || self.dow_star {
            dom_ok && dow_ok
        } else {
            dom_ok || dow_ok
        }
    }
}

fn parse_cron_field(
    field: &str,
    min: u32,
    max: u32,
    names: &[(&str, u32)],
    label: &str,
) -> Result<(Vec<u32>, bool), String> {
    if field.is_empty() {
        return Err(format!("empty {label} field"));
    }
    let is_star = field.starts_with('*');
    let mut values = Vec::new();
    for part in field.split(',') {
        if part.is_empty() {
            return Err(format!("empty item in {label} field"));
        }
        let (base, step_text) = match part.split_once('/') {
            Some((base, step)) => {
                if step.contains('/') {
                    return Err(format!("invalid step in {label} field: {part}"));
                }
                (base, Some(step))
            }
            None => (part, None),
        };
        let step = match step_text {
            Some(text) => {
                let step: u32 = text
                    .parse()
                    .map_err(|_| format!("invalid step in {label} field: {part}"))?;
                if step == 0 {
                    return Err(format!("step must be greater than zero in {label} field"));
                }
                step
            }
            None => 1,
        };
        let (start, end, single) = if base == "*" {
            (min, max, false)
        } else if let Some((start_text, end_text)) = base.split_once('-') {
            let start = parse_atom(start_text, names, label)?;
            let end = parse_atom(end_text, names, label)?;
            if start > end {
                return Err(format!("range start exceeds end in {label} field: {part}"));
            }
            (start, end, false)
        } else {
            let value = parse_atom(base, names, label)?;
            if step_text.is_some() {
                (value, max, true)
            } else {
                (value, value, false)
            }
        };
        if start < min || end > max {
            return Err(format!(
                "{label} value out of range {min}..={max} in field: {part}"
            ));
        }
        if single && step_text.is_none() {
            values.push(start);
        } else {
            let mut value = start;
            while value <= end {
                values.push(value);
                match value.checked_add(step) {
                    Some(next) => value = next,
                    None => break,
                }
            }
        }
    }
    values.sort_unstable();
    values.dedup();
    if values.is_empty() {
        return Err(format!("{label} field selects no values"));
    }
    Ok((values, is_star))
}

fn parse_atom(atom: &str, names: &[(&str, u32)], label: &str) -> Result<u32, String> {
    if atom.is_empty() {
        return Err(format!("empty value in {label} field"));
    }
    if let Ok(value) = atom.parse::<u32>() {
        return Ok(value);
    }
    let upper = atom.to_ascii_uppercase();
    names
        .iter()
        .find(|(name, _)| *name == upper)
        .map(|(_, value)| *value)
        .ok_or_else(|| format!("invalid value in {label} field: {atom}"))
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (
        if month <= 2 { year + 1 } else { year },
        month as u32,
        day as u32,
    )
}

#[allow(dead_code)]
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn weekday_from_days(days: i64) -> u32 {
    // 1970-01-01 was a Thursday (4 with Sunday = 0).
    (days + 4).rem_euclid(7) as u32
}

/// Formats a Unix timestamp as its UTC calendar day (`YYYY-MM-DD`).
pub(crate) fn utc_day_string(timestamp: i64) -> String {
    let (year, month, day) = civil_from_days(timestamp.div_euclid(86400));
    format!("{year:04}-{month:02}-{day:02}")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSchedule {
    id: String,
    schedule: String,
    session_id: String,
    prompt: String,
    #[serde(default = "default_enabled")]
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawScheduleDocument {
    schedules: Vec<RawSchedule>,
}

fn default_enabled() -> bool {
    true
}

/// Loads and validates the declarative schedule config. A missing file means no jobs.
pub(crate) fn load_schedules(path: &Path) -> Result<Vec<ScheduleJob>, DaemonError> {
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => {
            return Err(DaemonError::ScheduleConfig(format!(
                "could not read schedule file ({})",
                err.kind()
            )))
        }
    };
    let value: Value = serde_json::from_str(&content)
        .map_err(|err| DaemonError::ScheduleConfig(format!("invalid schedule JSON: {err}")))?;
    let raw_schedules: Vec<RawSchedule> = if value.is_array() {
        serde_json::from_value(value)
            .map_err(|err| DaemonError::ScheduleConfig(format!("invalid schedule entry: {err}")))?
    } else if value.is_object() {
        let document: RawScheduleDocument = serde_json::from_value(value).map_err(|err| {
            DaemonError::ScheduleConfig(format!("invalid schedule document: {err}"))
        })?;
        document.schedules
    } else {
        return Err(DaemonError::ScheduleConfig(
            "schedule config must be a JSON array or an object with 'schedules'".to_string(),
        ));
    };

    let mut seen_ids = HashSet::new();
    let mut jobs = Vec::with_capacity(raw_schedules.len());
    for raw in raw_schedules {
        if raw.id.trim().is_empty() {
            return Err(DaemonError::ScheduleConfig(
                "schedule id must not be empty".to_string(),
            ));
        }
        if !seen_ids.insert(raw.id.clone()) {
            return Err(DaemonError::ScheduleConfig(format!(
                "duplicate schedule id '{}'",
                raw.id
            )));
        }
        if raw.session_id.trim().is_empty() {
            return Err(DaemonError::ScheduleConfig(format!(
                "schedule '{}' has an empty session_id",
                raw.id
            )));
        }
        if raw.prompt.trim().is_empty() {
            return Err(DaemonError::ScheduleConfig(format!(
                "schedule '{}' has an empty prompt",
                raw.id
            )));
        }
        let schedule = CronSchedule::parse(&raw.schedule).map_err(|reason| {
            DaemonError::ScheduleConfig(format!(
                "invalid cron expression for schedule '{}': {reason}",
                raw.id
            ))
        })?;
        jobs.push(ScheduleJob {
            id: raw.id,
            session_id: raw.session_id,
            prompt: raw.prompt,
            enabled: raw.enabled,
            expression: raw.schedule.trim().to_string(),
            schedule,
        });
    }
    Ok(jobs)
}

/// Builds the secret-free scheduler summary exposed in health snapshots.
pub(crate) fn health_summary(
    store: &Store,
    jobs: &[ScheduleJob],
    limits: &SessionLimits,
) -> Result<SchedulerHealth, StoreError> {
    let enabled_jobs = jobs.iter().filter(|job| job.enabled).count();
    let mut next_due_at: Option<i64> = None;
    let mut last_run_at: Option<i64> = None;
    let mut last_run_job_id: Option<String> = None;
    let mut last_run_outcome: Option<String> = None;
    let mut last_run_tokens = 0u64;

    for job in jobs {
        let Some(state) = store.load_scheduler_job(&job.id)? else {
            continue;
        };
        if job.enabled {
            next_due_at = Some(match next_due_at {
                Some(current) => current.min(state.next_run_at),
                None => state.next_run_at,
            });
        }
        if let Some(run_at) = state.last_run_at {
            let is_newer = match last_run_at {
                Some(current) => run_at >= current,
                None => true,
            };
            if is_newer {
                last_run_at = Some(run_at);
                last_run_job_id = Some(job.id.clone());
                last_run_outcome = state.last_outcome;
                last_run_tokens = state.last_tokens;
            }
        }
    }

    Ok(SchedulerHealth {
        enabled_jobs,
        next_due_at,
        last_run_at,
        last_run_job_id,
        last_run_outcome,
        last_run_tokens,
        max_turns_per_day: limits.max_turns_per_day,
        max_tokens_per_day: limits.max_tokens_per_day,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(year: i64, month: u32, day: u32, hour: i64, minute: i64) -> i64 {
        days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60
    }

    #[test]
    fn cron_next_due_is_utc_and_strictly_after_the_reference_time() {
        let schedule = CronSchedule::parse("*/15 9-10 * * 1-5").unwrap();
        // 2026-01-01 is a Thursday.
        assert_eq!(
            schedule.next_after(ts(2026, 1, 1, 8, 59)),
            Some(ts(2026, 1, 1, 9, 0))
        );
        assert_eq!(
            schedule.next_after(ts(2026, 1, 1, 9, 0)),
            Some(ts(2026, 1, 1, 9, 15))
        );
        assert_eq!(
            schedule.next_after(ts(2026, 1, 2, 10, 45)),
            Some(ts(2026, 1, 5, 9, 0)),
            "Friday after 10:45 must jump to Monday 09:00 UTC"
        );
    }

    #[test]
    fn cron_supports_lists_ranges_names_steps_and_leap_days() {
        let schedule = CronSchedule::parse("0 0 29 FEB ?").err();
        assert!(schedule.is_some(), "'?' is not a supported cron field");
        let leap = CronSchedule::parse("0 0 29 FEB *").unwrap();
        assert_eq!(
            leap.next_after(ts(2026, 1, 1, 0, 0)),
            Some(ts(2028, 2, 29, 0, 0))
        );
        let named = CronSchedule::parse("5 4 * JAN MON").unwrap();
        assert_eq!(
            named.next_after(ts(2026, 1, 1, 0, 0)),
            Some(ts(2026, 1, 5, 4, 5)),
            "day-of-month wildcard and Monday restricted match Mondays"
        );
        let both_restricted = CronSchedule::parse("0 0 1 * MON").unwrap();
        assert_eq!(
            both_restricted.next_after(ts(2026, 1, 1, 0, 0)),
            Some(ts(2026, 1, 5, 0, 0)),
            "with both fields restricted, matching either day-of-month or day-of-week applies"
        );
        let sunday_seven = CronSchedule::parse("0 12 * * 7").unwrap();
        assert_eq!(
            sunday_seven.next_after(ts(2026, 1, 1, 0, 0)),
            Some(ts(2026, 1, 4, 12, 0))
        );
    }

    #[test]
    fn cron_star_prefix_keeps_day_fields_combined_with_and() {
        // A field starting with `*` sets the star flag even with a step.
        let step_one = CronSchedule::parse("0 9 */1 * MON").unwrap();
        assert_eq!(
            step_one.next_after(ts(2026, 1, 1, 0, 0)),
            Some(ts(2026, 1, 5, 9, 0)),
            "*/1 on day-of-month must only match Mondays, not every day"
        );

        let odd_mondays = CronSchedule::parse("0 9 */2 * MON").unwrap();
        assert_eq!(
            odd_mondays.next_after(ts(2026, 1, 1, 0, 0)),
            Some(ts(2026, 1, 5, 9, 0)),
            "*/2 on day-of-month and Monday must intersect"
        );
        assert_eq!(
            odd_mondays.next_after(ts(2026, 1, 5, 9, 0)),
            Some(ts(2026, 1, 19, 9, 0)),
            "the next even-date Monday must be skipped"
        );

        let step_dow = CronSchedule::parse("0 9 1 * */2").unwrap();
        assert_eq!(
            step_dow.next_after(ts(2026, 1, 1, 0, 0)),
            Some(ts(2026, 1, 1, 9, 0)),
            "1 January 2026 is a Thursday, selected by */2 weekdays"
        );
        assert_eq!(
            step_dow.next_after(ts(2026, 1, 1, 9, 0)),
            Some(ts(2026, 2, 1, 9, 0)),
            "1st of month must also fall on a stepped weekday (1 February is a Sunday)"
        );
    }

    #[test]
    fn cron_covers_star_steps_lists_ranges_and_case_insensitive_names() {
        let every_minute = CronSchedule::parse("* * * * *").unwrap();
        assert_eq!(
            every_minute.next_after(ts(2026, 1, 1, 0, 0)),
            Some(ts(2026, 1, 1, 0, 1))
        );

        let stepped_dow = CronSchedule::parse("0 9 * * */2").unwrap();
        assert_eq!(
            stepped_dow.next_after(ts(2026, 1, 1, 0, 0)),
            Some(ts(2026, 1, 1, 9, 0)),
            "Thursday 1 January 2026 is selected by */2 weekdays"
        );
        assert_eq!(
            stepped_dow.next_after(ts(2026, 1, 1, 9, 0)),
            Some(ts(2026, 1, 3, 9, 0)),
            "Friday is skipped, Saturday is selected"
        );

        let stepped_list = CronSchedule::parse("0 9 1-9/2,15 * *").unwrap();
        assert_eq!(
            stepped_list.next_after(ts(2026, 1, 1, 0, 0)),
            Some(ts(2026, 1, 1, 9, 0))
        );
        assert_eq!(
            stepped_list.next_after(ts(2026, 1, 1, 9, 0)),
            Some(ts(2026, 1, 3, 9, 0))
        );
        assert_eq!(
            stepped_list.next_after(ts(2026, 1, 9, 9, 0)),
            Some(ts(2026, 1, 15, 9, 0))
        );

        let stepped_months = CronSchedule::parse("0 0 1 1-12/3 *").unwrap();
        assert_eq!(
            stepped_months.next_after(ts(2026, 1, 1, 0, 0)),
            Some(ts(2026, 4, 1, 0, 0))
        );

        let dom_only = CronSchedule::parse("0 9 15 * *").unwrap();
        assert_eq!(
            dom_only.next_after(ts(2026, 1, 1, 0, 0)),
            Some(ts(2026, 1, 15, 9, 0))
        );

        let both_restricted = CronSchedule::parse("0 0 1 * MON").unwrap();
        assert_eq!(
            both_restricted.next_after(ts(2025, 12, 31, 23, 59)),
            Some(ts(2026, 1, 1, 0, 0)),
            "day-of-month alone matches even on a Thursday"
        );
        assert_eq!(
            both_restricted.next_after(ts(2026, 1, 1, 0, 0)),
            Some(ts(2026, 1, 5, 0, 0)),
            "day-of-week alone matches the following Monday"
        );

        let sunday_zero = CronSchedule::parse("0 12 * * 0").unwrap();
        let sunday_seven = CronSchedule::parse("0 12 * * 7").unwrap();
        assert_eq!(
            sunday_zero.next_after(ts(2026, 1, 1, 0, 0)),
            Some(ts(2026, 1, 4, 12, 0))
        );
        assert_eq!(
            sunday_seven.next_after(ts(2026, 1, 1, 0, 0)),
            Some(ts(2026, 1, 4, 12, 0))
        );

        let lowercase = CronSchedule::parse("5 4 * jan mon").unwrap();
        assert_eq!(
            lowercase.next_after(ts(2026, 1, 1, 0, 0)),
            Some(ts(2026, 1, 5, 4, 5))
        );
        let uppercase = CronSchedule::parse("5 4 * JAN MON").unwrap();
        assert_eq!(
            uppercase.next_after(ts(2026, 1, 1, 0, 0)),
            Some(ts(2026, 1, 5, 4, 5))
        );
    }

    #[test]
    fn invalid_cron_expressions_are_rejected() {
        for expression in [
            "",
            "* * * *",
            "* * * * * *",
            "60 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * * 13 *",
            "* * * * 8",
            "*/0 * * * *",
            "5-1 * * * *",
            "a * * * *",
            "1,,2 * * * *",
            "1 * * * * /2",
        ] {
            assert!(
                CronSchedule::parse(expression).is_err(),
                "expected invalid cron: {expression}"
            );
        }
    }

    #[test]
    fn utc_day_string_rolls_over_at_midnight_utc() {
        assert_eq!(utc_day_string(ts(2026, 1, 2, 0, 0)), "2026-01-02");
        assert_eq!(utc_day_string(ts(2026, 1, 1, 23, 59)), "2026-01-01");
        assert_eq!(utc_day_string(ts(2024, 2, 29, 12, 0)), "2024-02-29");
    }
}
