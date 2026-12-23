use crate::Bucket;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Comparison {
    GreaterThan,
    GreaterOrEqual,
    LessThan,
    LessOrEqual,
}

impl Comparison {
    fn breaches(self, v: f64, threshold: f64) -> bool {
        match self {
            Comparison::GreaterThan => v > threshold,
            Comparison::GreaterOrEqual => v >= threshold,
            Comparison::LessThan => v < threshold,
            Comparison::LessOrEqual => v <= threshold,
        }
    }
}

/// How periods without data count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Missing {
    /// Not counted; with no data at all the state is insufficient data.
    #[default]
    Missing,
    /// Not counted; with no data at all the state stays as it is.
    Ignore,
    Breaching,
    NotBreaching,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    /// A [`Bucket::stat`] name.
    pub statistic: String,
    pub period_s: i64,
    pub evaluation_periods: usize,
    /// Breaching periods needed to alarm, at most `evaluation_periods`.
    pub datapoints_to_alarm: usize,
    pub threshold: f64,
    pub comparison: Comparison,
    pub missing: Missing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Ok,
    Alarm,
    InsufficientData,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Evaluation {
    /// `None` when the state should stay as it is.
    pub state: Option<State>,
    /// The statistic of each evaluated period, oldest first.
    pub values: Vec<Option<f64>>,
    pub breaching: usize,
    pub reason: String,
}

pub(crate) const MAX_PERIODS: usize = 60_480;

pub(crate) fn evaluate(
    rule: &Rule,
    start_ms: i64,
    period_ms: i64,
    buckets: &[Bucket],
) -> Evaluation {
    // A week of the shortest (10 s) periods; the count comes from the request.
    let n = rule.evaluation_periods.clamp(1, MAX_PERIODS);
    let values: Vec<Option<f64>> = (0..n)
        .map(|i| {
            let at = start_ms + i as i64 * period_ms;
            buckets
                .iter()
                .find(|b| b.start_ms == at)
                .and_then(|b| b.stat(&rule.statistic))
        })
        .collect();
    let present = values.iter().flatten().count();
    let mut breaching = values
        .iter()
        .flatten()
        .filter(|v| rule.comparison.breaches(**v, rule.threshold))
        .count();
    if rule.missing == Missing::Breaching {
        breaching += n - present;
    }
    let needed = rule.datapoints_to_alarm.clamp(1, n);
    let shown: Vec<String> = values.iter().flatten().map(|v| format!("{v}")).collect();
    let state = if present == 0 && matches!(rule.missing, Missing::Missing) {
        Some(State::InsufficientData)
    } else if present == 0 && rule.missing == Missing::Ignore {
        None
    } else if breaching >= needed {
        Some(State::Alarm)
    } else {
        Some(State::Ok)
    };
    let reason = match state {
        Some(State::InsufficientData) => format!(
            "Threshold Crossed: no datapoints were received for {n} period{} and {n} missing datapoint{} {} treated as [Missing].",
            if n == 1 { "" } else { "s" },
            if n == 1 { "" } else { "s" },
            if n == 1 { "was" } else { "were" },
        ),
        _ => format!(
            "Threshold Crossed: {breaching} out of the last {n} datapoints [{}] {} the threshold ({}) (minimum {needed} datapoint{} for {} transition).",
            shown.join(", "),
            if breaching >= needed { "crossed" } else { "did not cross" },
            rule.threshold,
            if needed == 1 { "" } else { "s" },
            if breaching >= needed { "OK -> ALARM" } else { "ALARM -> OK" },
        ),
    };
    Evaluation {
        state,
        values,
        breaching,
        reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bucket(start_ms: i64, v: f64) -> Bucket {
        Bucket {
            start_ms,
            sum: v,
            count: 1.0,
            min: v,
            max: v,
            values: vec![v],
        }
    }

    fn rule(missing: Missing, m: usize) -> Rule {
        Rule {
            statistic: "Maximum".into(),
            period_s: 60,
            evaluation_periods: 3,
            datapoints_to_alarm: m,
            threshold: 10.0,
            comparison: Comparison::GreaterThan,
            missing,
        }
    }

    #[test]
    fn states() {
        let b = [bucket(0, 20.0), bucket(60_000, 5.0), bucket(120_000, 30.0)];
        let e = evaluate(&rule(Missing::Missing, 2), 0, 60_000, &b);
        assert_eq!((e.state, e.breaching), (Some(State::Alarm), 2));
        assert_eq!(e.values, [Some(20.0), Some(5.0), Some(30.0)]);
        assert_eq!(
            evaluate(&rule(Missing::Missing, 3), 0, 60_000, &b).state,
            Some(State::Ok)
        );

        assert_eq!(
            evaluate(&rule(Missing::Missing, 1), 0, 60_000, &[]).state,
            Some(State::InsufficientData)
        );
        assert_eq!(
            evaluate(&rule(Missing::Ignore, 1), 0, 60_000, &[]).state,
            None
        );
        assert_eq!(
            evaluate(&rule(Missing::Breaching, 3), 0, 60_000, &[]).state,
            Some(State::Alarm)
        );
        assert_eq!(
            evaluate(&rule(Missing::NotBreaching, 1), 0, 60_000, &[]).state,
            Some(State::Ok)
        );
        let one = [bucket(60_000, 50.0)];
        assert_eq!(
            evaluate(&rule(Missing::Breaching, 3), 0, 60_000, &one).state,
            Some(State::Alarm)
        );
        assert_eq!(
            evaluate(&rule(Missing::NotBreaching, 2), 0, 60_000, &one).state,
            Some(State::Ok)
        );
    }
}
