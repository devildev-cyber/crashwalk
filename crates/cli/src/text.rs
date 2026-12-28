//! The report for people.

use std::fmt::Write as _;

use crashwalk_explore::explorer::{describe_evidence, one_line};
use crashwalk_explore::{FaultKind, Reply};
use crashwalk_explore::{Report, Scenario, Verdict};

// Writing to a String cannot fail, so the results of write! are ignored here.

fn header(report: &Report) -> String {
    format!("crashwalk {}, {}, PostgreSQL {}\n\n", report.version, report.project, report.postgres)
}

pub fn explored(report: &Report) -> String {
    let mut out = header(report);
    let steps = &report.recording.delivery.steps;
    let _ = writeln!(out, "  step  kill      lose reply");
    for (at, step) in steps.iter().enumerate() {
        let verdict = |kind: FaultKind| {
            let same = |s: &&Scenario| s.fault.step == step.id && s.fault.kind == kind;
            match report.scenarios.iter().find(same).map(|s| s.verdict) {
                Some(Verdict::Survived) => "ok",
                Some(Verdict::Broken) => "BROKEN",
                Some(Verdict::Untested) => "UNTESTED",
                None => "-",
            }
        };
        let (kill, lose) = (verdict(FaultKind::Kill), verdict(FaultKind::LoseReply));
        let _ = writeln!(out, "  {:<4}  {kill:<8}  {lose:<10}  {}", at + 1, cut(&one_line(&step.text), 90));
    }
    out.push('\n');
    for scenario in report.scenarios.iter().filter(|s| s.verdict != Verdict::Survived) {
        out.push_str(&finding(scenario));
        let _ = writeln!(out, "    replay: {}\n", scenario.replay);
    }
    let counts = report.counts();
    let _ = write!(
        out,
        "{} steps, {} faults: {} survived, {} broke an invariant",
        steps.len(),
        report.scenarios.len(),
        counts.survived,
        counts.broken
    );
    if counts.untested > 0 {
        let _ = write!(out, ", {} could NOT be tested", counts.untested);
    }
    let _ = writeln!(out, " ({:.1} s)", report.seconds);
    out
}

pub fn replayed(report: &Report) -> String {
    let mut out = header(report);
    for scenario in &report.scenarios {
        for (at, delivery) in scenario.deliveries.iter().enumerate() {
            let _ = writeln!(out, "  delivery {}", at + 1);
            for step in &delivery.steps {
                let _ = write!(out, "    {:<11}  {}", step.id.to_string(), cut(&one_line(&step.text), 80));
                if let Some(key) = &step.key {
                    let _ = write!(out, "  key {key}");
                }
                if let Some(result) = &step.result {
                    let _ = write!(out, "  -> {}", one_line(result));
                }
                if step.rolled_back {
                    out.push_str("  (rolled back)");
                }
                out.push('\n');
                match step.reply {
                    Reply::Killed => out.push_str("    ^^^ the process was killed here\n"),
                    Reply::Lost => out.push_str("    ^^^ this reply was lost\n"),
                    Reply::Unfinished => out.push_str("    ^^^ not finished when the delivery ended\n"),
                    Reply::Delivered => {}
                }
            }
            let _ = writeln!(out, "    {}\n", delivery.ended.describe());
        }
        out.push_str(&finding(scenario));
    }
    out
}

fn finding(scenario: &Scenario) -> String {
    let kind = match scenario.fault.kind {
        FaultKind::Kill => "kill after",
        FaultKind::LoseReply => "lose the reply of",
    };
    let word = match scenario.verdict {
        Verdict::Survived => "ok",
        Verdict::Broken => "BROKEN",
        Verdict::Untested => "UNTESTED",
    };
    let mut out = String::new();
    let text = cut(&one_line(&scenario.step_text), 90);
    let _ = writeln!(out, "{word}  {kind} step {}  {text}", scenario.step_number);
    for evidence in &scenario.broken {
        let _ = writeln!(out, "    {}", describe_evidence(evidence));
    }
    if scenario.repeated == Some(false) {
        let _ = writeln!(out, "    a second run did not end the same way, so timing plays a part here");
    }
    if let Some(problem) = &scenario.problem {
        for line in problem.lines() {
            let _ = writeln!(out, "    {line}");
        }
    }
    out
}

fn cut(text: &str, longest: usize) -> String {
    match text.char_indices().nth(longest) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}
