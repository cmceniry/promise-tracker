//! The words for a reason that more than one view gives.

use promise_tracker::HoldsForAny;

/// Resolution, or a candidate search, ran out of work or met a name too long
/// to read.
pub const WORK_LIMIT: &str =
    "not resolved in full: resolution, or a search for values, stopped before it finished";

/// Nothing names a value for `variables`; `holds_for_any` are the promises
/// that answer them while holding for any value.
pub fn unfound(variables: &[String], holds_for_any: &[HoldsForAny]) -> String {
    let variables: Vec<String> = variables.iter().map(|v| format!("`{}`", v)).collect();
    let mut why = format!("no value found for {}", variables.join(", "));
    if !holds_for_any.is_empty() {
        let holders: Vec<String> = holds_for_any
            .iter()
            .map(|h| format!("{}'s `{}`", h.agent, h.promise))
            .collect();
        why.push_str(&format!(
            "; only {} answers, for any value",
            holders.join(" and ")
        ));
    }
    why
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unfound_names_the_variables_and_who_answers_for_any_value() {
        let holder = |agent: &str, promise: &str| HoldsForAny {
            variable: "a".into(),
            agent: agent.into(),
            promise: promise.into(),
        };
        let variables = ["a".to_string(), "b".to_string()];
        assert_eq!(unfound(&variables[..1], &[]), "no value found for `a`");
        assert_eq!(unfound(&variables, &[]), "no value found for `a`, `b`");
        assert_eq!(
            unfound(&variables[..1], &[holder("bk", "{{x}} backs up")]),
            "no value found for `a`; only bk's `{{x}} backs up` answers, for any value"
        );
        assert_eq!(
            unfound(
                &variables[..1],
                &[holder("k", "{{x}} up"), holder("m", "{{y}} up")]
            ),
            "no value found for `a`; only k's `{{x}} up` and m's `{{y}} up` answers, for any value"
        );
    }
}
