//! The report as JUnit XML: one test case for every fault.

use std::fmt::Write as _;

use crashwalk_explore::explorer::{describe_evidence, one_line};
use crashwalk_explore::{Report, Verdict};

pub fn junit(report: &Report) -> String {
    let counts = report.counts();
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    let suite = escape(&report.project);
    let _ = writeln!(
        out,
        "<testsuites>\n  <testsuite name=\"{suite}\" tests=\"{}\" failures=\"{}\" errors=\"{}\" skipped=\"0\" time=\"{:.1}\">",
        report.scenarios.len(),
        counts.broken,
        counts.untested,
        report.seconds
    );
    for scenario in &report.scenarios {
        let name =
            format!("{} at step {}: {}", scenario.fault.kind, scenario.step_number, one_line(&scenario.step_text));
        let _ = write!(out, "    <testcase classname=\"{suite}\" name=\"{}\"", escape(&name));
        let (element, details) = match scenario.verdict {
            Verdict::Survived => {
                out.push_str("/>\n");
                continue;
            }
            Verdict::Broken => {
                ("failure", scenario.broken.iter().map(describe_evidence).collect::<Vec<_>>().join("\n"))
            }
            Verdict::Untested => ("error", scenario.problem.clone().unwrap_or_default()),
        };
        let first = details.lines().next().unwrap_or_default();
        let _ = writeln!(
            out,
            ">\n      <{element} message=\"{}\">{}\n{}</{element}>\n    </testcase>",
            escape(first),
            escape(&details),
            escape(&format!("replay: {}", scenario.replay))
        );
    }
    out.push_str("  </testsuite>\n</testsuites>\n");
    out
}

/// XML 1.0 cannot contain most control characters, not even escaped.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\n' => out.push_str("&#10;"),
            '\t' => out.push_str("&#9;"),
            c if c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}') => out.push('\u{fffd}'),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::escape;

    #[test]
    fn text_cannot_break_out_of_the_file() {
        assert_eq!(escape("a<b & \"c\"\n\0]]>"), "a&lt;b &amp; &quot;c&quot;&#10;\u{fffd}]]&gt;");
    }
}
