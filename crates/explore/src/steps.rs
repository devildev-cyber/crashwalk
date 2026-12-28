//! Comparing the steps of two deliveries of the same job.

use std::collections::BTreeMap;

use crashwalk_proxy::Step;

/// The part of a step that may tell two occurrences of the same content apart.
type Details = (String, Vec<Option<String>>, Option<String>);

fn details(step: &Step) -> Details {
    (step.text.clone(), step.values.clone(), step.key.clone())
}

fn by_content(steps: &[Step]) -> BTreeMap<u32, Vec<&Step>> {
    let mut groups: BTreeMap<u32, Vec<&Step>> = BTreeMap::new();
    for step in steps {
        groups.entry(step.id.content).or_default().push(step);
    }
    groups
}

/// Why two runs without faults do not agree, or `None` if they took the same steps. Different steps may
/// change places, because position is not part of a step's identity.
pub fn disagreement(first: &[Step], second: &[Step]) -> Option<String> {
    let (first, second) = (by_content(first), by_content(second));
    for (one, other, name) in [(&first, &second, "first"), (&second, &first, "second")] {
        for (content, steps) in one {
            let others = other.get(content).map_or(0, Vec::len);
            if steps.len() > others {
                return Some(format!(
                    "two runs without faults took different steps: '{}' was sent {} times in the {name} run and {others} \
                     times in the other",
                    steps[0].text,
                    steps.len()
                ));
            }
        }
    }
    for (content, steps) in &first {
        let one: Vec<Details> = steps.iter().map(|step| details(step)).collect();
        let other: Vec<Details> = second.get(content).into_iter().flatten().map(|step| details(step)).collect();
        if one != other && sorted(one) == sorted(other) {
            return Some(ambiguous(&steps[0].text));
        }
    }
    None
}

/// Whether the step that got the fault was really another occurrence of the same content. `recorded` are
/// the steps of a run without faults.
pub fn mistaken(recorded: &[Step], hit: &Step) -> Option<String> {
    let same: Vec<&Step> = recorded.iter().filter(|step| step.id.content == hit.id.content).collect();
    let expected = same.iter().find(|step| step.id == hit.id)?;
    let taken = details(hit);
    let other = same.iter().any(|step| step.id != hit.id && details(step) == taken);
    (details(expected) != taken && other).then(|| ambiguous(&hit.text))
}

fn sorted(mut details: Vec<Details>) -> Vec<Details> {
    details.sort();
    details
}

fn ambiguous(text: &str) -> String {
    format!(
        "cannot tell two steps apart: '{text}' occurs several times, and the order changes from run to run. \
         Send these requests one after the other, or give them different texts"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crashwalk_proxy::identity::hash;
    use crashwalk_proxy::{Reply, StepId, StepKind};

    fn steps(list: &[(&str, &str)]) -> Vec<Step> {
        let mut counts = BTreeMap::new();
        list.iter()
            .map(|(text, value)| {
                let occurrence = counts.entry(*text).and_modify(|n| *n += 1).or_insert(1);
                Step {
                    id: StepId { content: hash(text), occurrence: *occurrence },
                    kind: StepKind::Sql,
                    channel: "database 1".into(),
                    text: (*text).into(),
                    values: vec![Some((*value).into())],
                    key: None,
                    result: None,
                    failed: false,
                    reply: Reply::Delivered,
                    rolled_back: false,
                }
            })
            .collect()
    }

    #[test]
    fn different_steps_may_change_places() {
        assert_eq!(disagreement(&steps(&[("a", "1"), ("b", "1")]), &steps(&[("b", "1"), ("a", "1")])), None);
    }

    #[test]
    fn a_random_value_does_not_matter() {
        assert_eq!(disagreement(&steps(&[("a", "x"), ("a", "1")]), &steps(&[("a", "y"), ("a", "1")])), None);
    }

    #[test]
    fn missing_and_swapped_steps_are_reported() {
        let missing = disagreement(&steps(&[("a", "1")]), &steps(&[("a", "1"), ("b", "1")])).unwrap();
        assert!(missing.contains("'b' was sent 1 times in the second run and 0"), "{missing}");
        let swapped = disagreement(&steps(&[("a", "1"), ("a", "2")]), &steps(&[("a", "2"), ("a", "1")])).unwrap();
        assert!(swapped.contains("cannot tell two steps apart"), "{swapped}");
    }

    #[test]
    fn a_fault_on_the_wrong_occurrence_is_noticed() {
        let recorded = steps(&[("a", "1"), ("a", "2")]);
        assert_eq!(mistaken(&recorded, &recorded[1]), None);
        let mut hit = recorded[1].clone();
        hit.values = vec![Some("1".into())];
        assert!(mistaken(&recorded, &hit).is_some());
        hit.values = vec![Some("random".into())];
        assert_eq!(mistaken(&recorded, &hit), None);
    }
}
