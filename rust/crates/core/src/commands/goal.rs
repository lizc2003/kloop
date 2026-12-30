use super::SlashResult;
use crate::goal::GoalAction;
use crate::goal::GoalSpec;
use crate::goal::MAX_OBJECTIVE_CHARS;

pub const SUMMARY: &str = "Keep working until a goal is met";
pub(crate) const USAGE: &str = "usage: /goal [--check \"<command>\"] [--max-turns N] <goal>, or /goal, /goal resume, /goal clear";

pub fn run(args: &str) -> SlashResult {
    match parse(args) {
        Ok(action) => SlashResult::goal(action),
        Err(error) => SlashResult::message(format!("/goal: {error}\n{USAGE}")),
    }
}

/// Options come first, then the goal exactly as typed: a `--flag` inside the
/// goal's own text is text.
fn parse(args: &str) -> Result<GoalAction, String> {
    let mut rest = args.trim();
    match rest {
        "" => return Ok(GoalAction::Show),
        "resume" => return Ok(GoalAction::Resume),
        // A single word that asks to stop is never the text of a goal.
        "clear" | "stop" | "off" | "cancel" => return Ok(GoalAction::Clear),
        _ => {}
    }
    let mut check = None;
    let mut max_turns = None;
    while rest.starts_with("--") {
        let (option, after) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let (value, after) = match option {
            "--" => {
                rest = after.trim_start();
                break;
            }
            "--check" | "--max-turns" => take_value(option, after.trim_start())?,
            _ => return Err(format!("unknown option {option}")),
        };
        let repeated = if option == "--check" {
            if value.trim().is_empty() {
                return Err("--check needs a command".into());
            }
            check.replace(value).is_some()
        } else {
            let turns = value
                .parse::<u32>()
                .ok()
                .filter(|turns| *turns > 0)
                .ok_or("--max-turns needs a whole number of at least 1")?;
            max_turns.replace(turns).is_some()
        };
        if repeated {
            return Err(format!("{option} was given twice"));
        }
        rest = after.trim_start();
    }
    if rest.is_empty() {
        return Err("say what the goal is after the options".into());
    }
    let chars = rest.chars().count();
    if chars > MAX_OBJECTIVE_CHARS {
        return Err(format!(
            "the goal is {chars} characters, limit {MAX_OBJECTIVE_CHARS}; put the details in a file and name it in the goal"
        ));
    }
    Ok(GoalAction::Set(GoalSpec {
        objective: rest.to_string(),
        check,
        max_turns,
    }))
}

/// One option value: a bare word, or a quoted one. Inside double quotes only
/// `\"` and `\\` are escapes, so a regex in the command survives as typed;
/// single quotes take everything literally.
fn take_value<'a>(option: &str, text: &'a str) -> Result<(String, &'a str), String> {
    let quote = match text.chars().next() {
        None => return Err(format!("{option} needs a value")),
        Some(quote @ ('"' | '\'')) => quote,
        Some(_) => {
            let (word, after) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
            return Ok((word.to_string(), after));
        }
    };
    let mut value = String::new();
    let mut chars = text.char_indices().skip(1).peekable();
    while let Some((index, c)) = chars.next() {
        if c == quote {
            let after = &text[index + c.len_utf8()..];
            if after.chars().next().is_some_and(|c| !c.is_whitespace()) {
                return Err(format!("{option}: put a space after the closing quote"));
            }
            return Ok((value, after));
        }
        if c == '\\'
            && quote == '"'
            && let Some((_, escaped)) = chars.next_if(|(_, next)| matches!(next, '"' | '\\'))
        {
            value.push(escaped);
            continue;
        }
        value.push(c);
    }
    Err(format!("{option}: the quote is not closed"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(objective: &str, check: &str, max_turns: Option<u32>) -> Result<GoalAction, String> {
        Ok(GoalAction::Set(GoalSpec {
            objective: objective.into(),
            check: Some(check.into()),
            max_turns,
        }))
    }

    #[test]
    fn subcommands_are_exact_words() {
        assert_eq!(parse("  "), Ok(GoalAction::Show));
        assert_eq!(parse("resume"), Ok(GoalAction::Resume));
        for word in [" clear ", "stop", "off", "cancel"] {
            assert_eq!(parse(word), Ok(GoalAction::Clear), "{word}");
        }
        // A goal that merely starts with the word is a goal, not a subcommand.
        assert_eq!(
            parse("--check true clear the backlog"),
            set("clear the backlog", "true", None)
        );
    }

    #[test]
    fn options_come_first_and_the_goal_stays_as_typed() {
        assert_eq!(
            parse("--check \"cargo test -p core\" fix  it\nkeep --check as is"),
            set("fix  it\nkeep --check as is", "cargo test -p core", None)
        );
        assert_eq!(
            parse("--max-turns 40 --check make do it"),
            set("do it", "make", Some(40))
        );
        assert_eq!(
            parse("--check make -- --strict mode works"),
            set("--strict mode works", "make", None)
        );
    }

    #[test]
    fn a_goal_needs_no_options() {
        for (args, max_turns) in [
            ("stop the flaky tests, or stop after 20 turns", None),
            (
                "--max-turns 3 stop the flaky tests, or stop after 20 turns",
                Some(3),
            ),
        ] {
            assert_eq!(
                parse(args),
                Ok(GoalAction::Set(GoalSpec {
                    objective: "stop the flaky tests, or stop after 20 turns".into(),
                    check: None,
                    max_turns,
                }))
            );
        }
    }

    #[test]
    fn quoting_keeps_the_command_as_typed() {
        assert_eq!(
            parse(r#"--check "grep -q \"a\\b\" \d+ 'x'" go"#),
            set("go", r#"grep -q "a\b" \d+ 'x'"#, None)
        );
        assert_eq!(
            parse(r#"--check 'grep "\\" 文件' go"#),
            set("go", r#"grep "\\" 文件"#, None)
        );
    }

    #[test]
    fn a_malformed_line_sets_nothing() {
        let too_long = format!("--check true {}", "字".repeat(MAX_OBJECTIVE_CHARS + 1));
        for (args, expected) in [
            ("--check", "--check needs a value"),
            ("--check \"\" go", "--check needs a command"),
            ("--check \"make go", "not closed"),
            ("--check \"make\"go now", "space after the closing quote"),
            ("--check make", "say what the goal is"),
            ("--check make --check true go", "given twice"),
            ("--max-turns 0 --check make go", "at least 1"),
            ("--max-turns many --check make go", "at least 1"),
            ("--model x --check make go", "unknown option --model"),
            (too_long.as_str(), "limit 4000"),
        ] {
            let error = parse(args).expect_err(args);
            assert!(error.contains(expected), "{args}: {error}");
        }
        let at_limit = format!("--check true {}", "字".repeat(MAX_OBJECTIVE_CHARS));
        assert!(parse(&at_limit).is_ok());
    }
}
