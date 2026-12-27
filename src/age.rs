//! How long something must be untouched to count as old. The slider of the
//! window picks one of the stops below. They are about as far from each other
//! on a logarithmic scale, from minutes to years.

use std::time::Duration;

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;
const MONTH: u64 = 30 * DAY;
const YEAR: u64 = 365 * DAY;

/// The ages that the slider can set, the shortest first.
pub const STOPS: [(Duration, &str); 22] = [
    (Duration::from_secs(5 * MINUTE), "5 minutes"),
    (Duration::from_secs(10 * MINUTE), "10 minutes"),
    (Duration::from_secs(20 * MINUTE), "20 minutes"),
    (Duration::from_secs(30 * MINUTE), "30 minutes"),
    (Duration::from_secs(HOUR), "1 hour"),
    (Duration::from_secs(2 * HOUR), "2 hours"),
    (Duration::from_secs(4 * HOUR), "4 hours"),
    (Duration::from_secs(8 * HOUR), "8 hours"),
    (Duration::from_secs(12 * HOUR), "12 hours"),
    (Duration::from_secs(DAY), "1 day"),
    (Duration::from_secs(2 * DAY), "2 days"),
    (Duration::from_secs(3 * DAY), "3 days"),
    (Duration::from_secs(7 * DAY), "1 week"),
    (Duration::from_secs(14 * DAY), "2 weeks"),
    (Duration::from_secs(MONTH), "1 month"),
    (Duration::from_secs(2 * MONTH), "2 months"),
    (Duration::from_secs(3 * MONTH), "3 months"),
    (Duration::from_secs(6 * MONTH), "6 months"),
    (Duration::from_secs(YEAR), "1 year"),
    (Duration::from_secs(2 * YEAR), "2 years"),
    (Duration::from_secs(3 * YEAR), "3 years"),
    (Duration::from_secs(5 * YEAR), "5 years"),
];

/// The marks under the slider.
pub const MARKS: [(Duration, &str); 6] = [
    (Duration::from_secs(5 * MINUTE), "5 min"),
    (Duration::from_secs(HOUR), "1 hour"),
    (Duration::from_secs(DAY), "1 day"),
    (Duration::from_secs(MONTH), "1 month"),
    (Duration::from_secs(YEAR), "1 year"),
    (Duration::from_secs(5 * YEAR), "5 years"),
];

/// Where `age` is on the slider, from 0 to 1.
pub fn position(age: Duration) -> f32 {
    let log = |age: Duration| age.as_secs_f64().max(1.0).ln();
    let (first, last) = (log(STOPS[0].0), log(STOPS[STOPS.len() - 1].0));
    ((log(age) - first) / (last - first)).clamp(0.0, 1.0) as f32
}

/// The stop nearest to `position` on the slider.
pub fn at(position: f32) -> Duration {
    stop_near(position).0
}

/// `age` in words, such as "8 hours".
pub fn words(age: Duration) -> &'static str {
    stop_near(self::position(age)).1
}

fn stop_near(position: f32) -> (Duration, &'static str) {
    let far = |stop: &(Duration, &str)| (self::position(stop.0) - position).abs();
    STOPS
        .into_iter()
        .min_by(|a, b| far(a).total_cmp(&far(b)))
        .unwrap_or(STOPS[0])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_stop_has_its_own_place_on_the_slider() {
        assert_eq!(position(STOPS[0].0), 0.0);
        assert_eq!(position(STOPS[STOPS.len() - 1].0), 1.0);
        for (age, text) in STOPS {
            assert_eq!(at(position(age)), age, "{text}");
            assert_eq!(words(age), text);
        }
        // The scale is logarithmic: the steps differ by a factor of about
        // two in place, though the ages grow half a million times.
        let steps: Vec<f32> = STOPS
            .windows(2)
            .map(|pair| position(pair[1].0) - position(pair[0].0))
            .collect();
        assert!(
            steps.iter().all(|step| (0.02..0.07).contains(step)),
            "{steps:?}"
        );
        for (age, text) in MARKS {
            assert!(STOPS.iter().any(|stop| stop.0 == age), "{text}");
        }
    }

    #[test]
    fn a_place_outside_the_slider_is_its_end() {
        assert_eq!(at(-1.0), STOPS[0].0);
        assert_eq!(at(2.0), STOPS[STOPS.len() - 1].0);
        assert_eq!(words(Duration::ZERO), "5 minutes");
    }
}
