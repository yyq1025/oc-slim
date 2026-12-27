//! The first part of the system prompt. Some models work better with one of their own.

use crate::model::Chosen;
use crate::tool::Definition;

const USUAL: &str = include_str!("../agent/prompt/system.txt");

/// How a text for a model goes together with the usual one.
enum Mode {
    Instead,
    After,
    AfterTheFirstLine,
}

/// The texts for this model, in the order they are applied.
fn own(model: &Chosen) -> Vec<(&'static str, Mode)> {
    macro_rules! text {
        ($name:literal) => {
            include_str!(concat!("../agent/prompt/model/", $name, ".txt"))
        };
    }
    let id = model.reference.id.to_lowercase();
    let has = |part: &str| id.contains(part);
    let mut texts = vec![];
    if has("gpt-astra-latest") {
        texts.push((text!("gpt-astra-6.3"), Mode::Instead));
    } else if ["gpt-6.2", "gpt-6-2", "gpt-62", "gpt-latest", "gpt-sol-latest", "gpt-terra-latest"].into_iter().any(has)
    {
        texts.push((text!("gpt-6.2"), Mode::Instead));
    } else if has("gpt") {
        let text = match astra(&id) {
            None => text!("gpt"),
            Some(version) if version >= (6, 3) => text!("gpt-astra-6.3"),
            Some(_) => text!("gpt-astra"),
        };
        texts.push((text, Mode::Instead));
    }
    if has("claude") {
        texts.push((text!("anthropic"), Mode::After));
    }
    if has("trinity") {
        texts.push((text!("trinity"), Mode::Instead));
    }
    if has("muse-ember") {
        texts.push((text!("meta-ember"), Mode::AfterTheFirstLine));
    }
    if has("muse") {
        texts.push((text!("meta"), Mode::After));
    }
    // Not every Kimi says so in its name, so the family counts first.
    let is_kimi = match model.family.as_deref().filter(|family| !family.is_empty()) {
        Some(family) => family.to_lowercase().starts_with("kimi"),
        None => has("kimi") || model.name.to_lowercase().contains("kimi"),
    };
    if is_kimi {
        texts.push((text!("kimi"), Mode::After));
    }
    texts
}

/// The version of a GPT Astra, `(0, 0)` if it has none; nothing for other models.
fn astra(id: &str) -> Option<(u32, u32)> {
    if !id.contains("astra") {
        return None;
    }
    let version = regex::Regex::new(r"gpt-(\d)(?:[.-]?(\d+))?-astra(?-u:\b)").ok()?;
    let Some(found) = version.captures(id) else { return Some((0, 0)) };
    let number = |group| found.get(group).and_then(|text: regex::Match| text.as_str().parse().ok()).unwrap_or(0);
    Some((number(1), number(2)))
}

/// The start of the system prompt, with advice for the tools that are there.
pub fn base(model: &Chosen, tools: &[Definition]) -> String {
    let mut prompt = with_advice(USUAL, tools);
    for (text, mode) in own(model) {
        let text = with_advice(text, tools);
        prompt = match mode {
            Mode::Instead => text,
            Mode::After => format!("{prompt}\n\n{text}"),
            Mode::AfterTheFirstLine => {
                let (head, tail) = prompt.split_once('\n').unwrap_or((&prompt, ""));
                match tail.trim_start_matches('\n') {
                    "" => format!("{head}\n\n{text}"),
                    tail => format!("{head}\n\n{}\n\n{tail}", text.trim_end()),
                }
            }
        };
    }
    prompt.trim_end().to_owned()
}

fn with_advice(text: &str, tools: &[Definition]) -> String {
    const SHELL: &str = "- Prefer dedicated tools over shell commands; fall back to the shell when a tool cannot do \
        what you need.\n- Do not chain shell commands with separators like `echo \"====\";` or `printf '---'`; the \
        output becomes noisy in a way that makes the user's side of the conversation worse.";
    const WRITE: &str = "- Use the write tool to create files or completely replace their content. Prefer using the \
        edit tool for targeted changes.";
    const EDIT: &str = "- Use the edit tool for targeted changes to existing text files. It replaces the exact text \
        in `oldString` with `newString`, and the values must differ. By default, `oldString` must occur exactly \
        once. If it occurs multiple times, include more surrounding context to make it unique or set `replaceAll` to \
        true to replace every occurrence.";
    let advice = [("shell", SHELL), ("write", WRITE), ("edit", EDIT)];
    let useful = advice.iter().filter(|(name, _)| tools.iter().any(|tool| tool.name == *name));
    let useful: Vec<_> = useful.map(|(_, advice)| *advice).collect();
    text.replacen("${OPENCODE_TOOL_GUIDANCE}", &useful.join("\n"), 1)
}

#[cfg(test)]
mod tests {
    use super::astra;

    #[test]
    fn versions_of_astra() {
        assert_eq!(astra("gpt-5.1"), None);
        assert_eq!(astra("gpt-6.3-astra"), Some((6, 3)));
        assert_eq!(astra("gpt-7-astra-fast"), Some((7, 0)));
        assert_eq!(astra("gpt-astra"), Some((0, 0)));
    }
}
