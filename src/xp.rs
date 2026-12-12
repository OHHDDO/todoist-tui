use chrono::NaiveDate;
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Default)]
pub struct Summary {
    pub today_count: usize,
    pub streak_days: usize,
}

pub fn summarize(
    counts: &HashMap<NaiveDate, usize>,
    _priorities: &HashMap<NaiveDate, Vec<u8>>,
    today: NaiveDate,
) -> Summary {
    let mut summary = Summary {
        today_count: counts.get(&today).copied().unwrap_or(0),
        ..Summary::default()
    };
    let start = if summary.today_count > 0 {
        today
    } else {
        today - chrono::Duration::days(1)
    };
    let mut day = start;
    while counts.get(&day).copied().unwrap_or(0) > 0 {
        summary.streak_days += 1;
        day -= chrono::Duration::days(1);
    }
    summary
}
