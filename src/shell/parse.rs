//! Finds the commands in a line of shell script, so that each can be approved on its own.

use std::path::{Path, PathBuf};

use tree_sitter::{Node, Parser};

/// What a script does, as far as it can be told without running it.
#[derive(Debug, Default, PartialEq)]
pub struct Script {
    pub commands: Vec<Command>,
    /// Folders it changes to, as written.
    pub folders: Vec<PathBuf>,
}

#[derive(Debug, PartialEq)]
pub struct Command {
    pub text: String,
    /// The pattern that approves commands like this one.
    pub pattern: String,
}

/// Why a script cannot be told apart.
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
pub enum Opaque {
    #[error("unterminated-quote")]
    Quote,
    #[error("invalid-structure")]
    Structure,
    #[error("dynamic-execution")]
    Dynamic,
}

/// Programs whose first argument says what they do, as `git status`.
#[rustfmt::skip]
const TWO_WORDS: &[&str] = &[
    "bazel", "brew", "bun", "cargo", "cdk", "cf", "cmake", "composer", "consul", "crictl", "deno", "docker", "eksctl",
    "firebase", "flyctl", "git", "go", "gradle", "helm", "heroku", "hugo", "ip", "kind", "kubectl", "kustomize", "make",
    "mc", "minikube", "mongosh", "mysql", "mvn", "ng", "npm", "npx", "nvm", "nx", "openssl", "pip", "pipenv", "pnpm",
    "poetry", "podman", "psql", "pulumi", "python", "pyenv", "rake", "rbenv", "redis-cli", "rustup", "serverless",
    "skaffold", "sls", "sst", "swift", "systemctl", "terraform", "tmux", "turbo", "ufw", "vault", "vercel", "volta",
    "wp", "yarn",
];
const THREE_WORDS: &[&str] = &["aws", "az", "doctl", "gcloud", "gh", "sfdx"];
#[rustfmt::skip]
const THREE_WORDS_AFTER: &[&str] = &[
    "bun run", "bun x", "cargo add", "cargo run", "consul kv", "deno task", "docker builder", "docker compose",
    "docker container", "docker image", "docker network", "docker volume", "eksctl create", "git config", "git remote",
    "git stash", "ip addr", "ip link", "ip netns", "ip route", "kind create", "kubectl kustomize", "kubectl rollout",
    "mc admin", "npm exec", "npm init", "npm run", "npm view", "openssl req", "openssl x509", "pnpm dlx", "pnpm exec",
    "pnpm run", "podman container", "podman image", "pulumi stack", "terraform workspace", "vault auth", "vault kv",
    "yarn dlx", "yarn run",
];
const CHANGE_FOLDER: &[&str] = &["cd", "chdir", "popd", "pushd"];

pub fn parse(script: &str, home: &Path) -> Result<Script, Opaque> {
    let mut parser = Parser::new();
    parser.set_language(&tree_sitter_bash::LANGUAGE.into()).map_err(|_| Opaque::Structure)?;
    let tree = parser.parse(script, None).ok_or(Opaque::Structure)?;
    let root = tree.root_node();
    if root.has_error() {
        return Err(if quotes_match(script) { Opaque::Structure } else { Opaque::Quote });
    }
    let mut reader = Reader { source: script, home, script: Script::default() };
    reader.visit(root)?;
    Ok(reader.script)
}

fn quotes_match(script: &str) -> bool {
    let (mut open, mut escaped) = (None, false);
    for c in script.chars() {
        match (open, c) {
            _ if escaped => escaped = false,
            (None | Some('"'), '\\') => escaped = true,
            (None, '\'' | '"') => open = Some(c),
            (Some(quote), c) if quote == c => open = None,
            _ => {}
        }
    }
    open.is_none()
}

struct Reader<'a> {
    source: &'a str,
    home: &'a Path,
    script: Script,
}

impl<'a> Reader<'a> {
    fn text(&self, node: Node) -> &'a str {
        &self.source[node.byte_range()]
    }

    fn visit(&mut self, node: Node) -> Result<(), Opaque> {
        match node.kind() {
            "command" => self.command(node, node.end_byte())?,
            "redirected_statement" => return self.redirected(node),
            _ => {}
        }
        self.children(node)
    }

    fn children(&mut self, node: Node) -> Result<(), Opaque> {
        let mut cursor = node.walk();
        node.named_children(&mut cursor).try_for_each(|child| self.visit(child))
    }

    /// A redirection belongs to the command before it. After a loop or a block it stands for itself.
    fn redirected(&mut self, node: Node) -> Result<(), Opaque> {
        let body = node.child_by_field_name("body");
        let last = body.and_then(last_command);
        let mut cursor = node.walk();
        let redirects: Vec<_> = node.named_children(&mut cursor).filter(|child| Some(*child) != body).collect();
        match (body, last) {
            (Some(body), Some(last)) => self.until(body, last, node.end_byte())?,
            (body, _) => {
                if let Some(body) = body {
                    self.visit(body)?;
                }
                if let Some(first) = redirects.first() {
                    let text = self.source[first.start_byte()..node.end_byte()].trim_end();
                    let sign = text.split_whitespace().next().unwrap_or(text);
                    self.add(text, format!("{sign} *"));
                }
            }
        }
        redirects.into_iter().try_for_each(|redirect| self.children(redirect))
    }

    /// Visits `node`, where the command `last` reaches up to `end`.
    fn until(&mut self, node: Node, last: Node, end: usize) -> Result<(), Opaque> {
        if node == last {
            self.command(node, end)?;
            return self.children(node);
        }
        let mut cursor = node.walk();
        let children: Vec<_> = node.named_children(&mut cursor).collect();
        for child in children {
            match child.byte_range().contains(&last.start_byte()) {
                true => self.until(child, last, end)?,
                false => self.visit(child)?,
            }
        }
        Ok(())
    }

    fn command(&mut self, node: Node, end: usize) -> Result<(), Opaque> {
        let mut cursor = node.walk();
        let words: Vec<&str> = node
            .named_children(&mut cursor)
            .filter(|child| !child.kind().ends_with("_redirect") && child.kind() != "variable_assignment")
            .map(|child| self.text(child))
            .collect();
        let text = self.source[node.start_byte()..end].trim_end();
        if words.is_empty() {
            return Ok(());
        }
        // An alias can give any name to any command.
        if words[0] == "alias" && words.iter().any(|word| word.contains('=')) {
            return Err(Opaque::Dynamic);
        }
        let start = words.iter().position(|word| !matches!(*word, "builtin" | "command")).unwrap_or(0);
        if CHANGE_FOLDER.contains(&words[start]) {
            let folders = self.folders(&words[start..]);
            let known = folders.iter().all(Option::is_some) && !folders.is_empty();
            self.script.folders.extend(folders.into_iter().flatten());
            if known && start == 0 {
                return Ok(());
            }
        }
        self.add(text, format!("{} *", prefix(&words).join(" ")));
        Ok(())
    }

    fn add(&mut self, text: &str, pattern: String) {
        self.script.commands.push(Command { text: text.to_owned(), pattern });
    }

    /// Where a `cd` goes; nothing for a place that only the shell knows.
    fn folders(&self, words: &[&str]) -> Vec<Option<PathBuf>> {
        if words[0] == "popd" {
            return vec![];
        }
        let mut options = true;
        let mut places = vec![];
        for word in &words[1..] {
            match *word {
                "--" if options => options = false,
                "-" => places.push(None),
                word if options && word.starts_with('-') => {}
                word => places.push(self.folder(word)),
            }
        }
        places
    }

    fn folder(&self, word: &str) -> Option<PathBuf> {
        match word.strip_prefix('~') {
            None => plain(word).map(PathBuf::from),
            Some("") => Some(self.home.to_owned()),
            Some(rest) => plain(rest.strip_prefix('/')?).map(|rest| self.home.join(rest)),
        }
    }
}

/// The simple command that `node` ends with.
fn last_command(node: Node) -> Option<Node> {
    match node.kind() {
        "command" => Some(node),
        "pipeline" | "list" | "negated_command" => {
            last_command(node.named_child(u32::try_from(node.named_child_count()).ok()?.checked_sub(1)?)?)
        }
        _ => None,
    }
}

fn prefix<'w, 'a>(words: &'w [&'a str]) -> &'w [&'a str] {
    let two = words.get(1).map(|second| format!("{} {second}", words[0]));
    let count = match () {
        () if two.is_some_and(|two| THREE_WORDS_AFTER.contains(&two.as_str())) => 3,
        () if THREE_WORDS.contains(&words[0]) => 3,
        () if TWO_WORDS.contains(&words[0]) => 2,
        () => 1,
    };
    &words[..count.min(words.len())]
}

/// A word without its quotes, or nothing if the shell would replace a part of it.
fn plain(word: &str) -> Option<String> {
    let mut text = String::new();
    let mut quote = None;
    let mut rest = word.chars();
    while let Some(c) = rest.next() {
        match (quote, c) {
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (Some('\''), c) => text.push(c),
            (_, '$' | '`') => return None,
            (Some(_), '\\') => match rest.next()? {
                c @ ('"' | '\\' | '$' | '`') => text.push(c),
                c => text.extend(['\\', c]),
            },
            (Some(_), c) => text.push(c),
            (None, '\'' | '"') => quote = Some(c),
            (None, '\\') => text.push(rest.next()?),
            (None, '*' | '?' | '[' | '{') => return None,
            (None, c) => text.push(c),
        }
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(script: &str) -> (Vec<(String, String)>, Vec<String>) {
        let found = parse(script, Path::new("/home/u")).unwrap();
        let commands = found.commands.into_iter().map(|command| (command.text, command.pattern)).collect();
        (commands, found.folders.iter().map(|folder| folder.to_string_lossy().into_owned()).collect())
    }

    /// Each script with its commands and their patterns, as the original finds them.
    #[test]
    fn commands() {
        #[rustfmt::skip]
        let cases: &[(&str, &[(&str, &str)])] = &[
            ("echo hi", &[("echo hi", "echo *")]),
            ("ls -la | grep x && rm -rf /tmp/x; echo done",
             &[("ls -la", "ls *"), ("grep x", "grep *"), ("rm -rf /tmp/x", "rm *"), ("echo done", "echo *")]),
            ("X=1 rm -rf a", &[("X=1 rm -rf a", "rm *")]),
            ("X=1", &[]),
            ("export A=1 B=$(whoami)", &[("whoami", "whoami *")]),
            ("echo no > no.txt", &[("echo no > no.txt", "echo *")]),
            ("a | b > f 2>&1", &[("a", "a *"), ("b > f 2>&1", "b *")]),
            ("{ a; b; } > f", &[("a", "a *"), ("b", "b *"), ("> f", "> *")]),
            ("git remote add x y", &[("git remote add x y", "git remote add *")]),
            ("aws s3 ls", &[("aws s3 ls", "aws s3 ls *")]),
            ("python x.py", &[("python x.py", "python x.py *")]),
            ("for f in *.txt; do cat $f; done", &[("cat $f", "cat *")]),
            ("while read l; do echo $l; done < in.txt",
             &[("read l", "read *"), ("echo $l", "echo *"), ("< in.txt", "< *")]),
            ("echo $(rm -rf x)", &[("echo $(rm -rf x)", "echo *"), ("rm -rf x", "rm *")]),
            ("echo `rm y`", &[("echo `rm y`", "echo *"), ("rm y", "rm *")]),
            ("cat <<EOF\nhi $(rm z)\nEOF", &[("cat <<EOF\nhi $(rm z)\nEOF", "cat *"), ("rm z", "rm *")]),
            ("cat <<'EOF' > out\nhi\nEOF", &[("cat <<'EOF' > out\nhi\nEOF", "cat *")]),
            ("f() { rm q; }; f", &[("rm q", "rm *"), ("f", "f *")]),
            ("sudo rm x", &[("sudo rm x", "sudo *")]),
            ("[[ -f a ]] && echo b", &[("echo b", "echo *")]),
            ("! ls", &[("ls", "ls *")]),
            ("echo hi # comment", &[("echo hi", "echo *")]),
            ("> f", &[("> f", "> *")]),
            ("diff <(ls a) <(ls b)",
             &[("diff <(ls a) <(ls b)", "diff *"), ("ls a", "ls *"), ("ls b", "ls *")]),
            ("case $x in a) rm a;; esac", &[("rm a", "rm *")]),
            ("\"rm\" x", &[("\"rm\" x", "\"rm\" *")]),
            ("echo ${X:-$(rm k)}", &[("echo ${X:-$(rm k)}", "echo *"), ("rm k", "rm *")]),
            ("a=$(ls)", &[("ls", "ls *")]),
            ("cat <<< hi", &[("cat <<< hi", "cat *")]),
            ("$(echo rm) x", &[("$(echo rm) x", "$(echo rm) *"), ("echo rm", "echo *")]),
            ("a\nb", &[("a", "a *"), ("b", "b *")]),
            ("exit 5", &[("exit 5", "exit *")]),
            ("", &[]),
        ];
        for (script, wanted) in cases {
            let wanted: Vec<_> = wanted.iter().map(|(text, save)| ((*text).to_owned(), (*save).to_owned())).collect();
            assert_eq!(read(script).0, wanted, "{script}");
        }
    }

    #[test]
    fn folders() {
        for (script, commands, folders) in [
            ("(cd sub && ls)", 1, vec!["sub"]),
            ("cd ~/x", 0, vec!["/home/u/x"]),
            ("cd 'a b'; ls", 1, vec!["a b"]),
            ("cd $HOME", 1, vec![]),
            ("cd -", 1, vec![]),
            ("cd", 1, vec![]),
            ("cd -P sub", 0, vec!["sub"]),
            ("popd", 1, vec![]),
            ("builtin cd a", 1, vec!["a"]),
        ] {
            let found = read(script);
            assert_eq!(
                (found.0.len(), found.1),
                (commands, folders.into_iter().map(str::to_owned).collect()),
                "{script}"
            );
        }
    }

    #[test]
    #[ignore = "prints what is found in CASES"]
    fn print_cases() {
        let cases = std::fs::read_to_string(std::env::var("CASES").unwrap()).unwrap();
        for line in cases.lines() {
            let (script, dialect, _): (String, String, serde_json::Value) = serde_json::from_str(line).unwrap();
            let found = match parse(&script, Path::new("/home/u")) {
                Ok(found) => serde_json::json!({
                    "commands": found.commands.iter().map(|c| [&c.text, &c.pattern]).collect::<Vec<_>>(),
                    "folders": found.folders,
                }),
                Err(reason) => reason.to_string().into(),
            };
            println!("CASE {}", serde_json::json!([script, dialect, found]));
        }
    }

    #[test]
    fn opaque() {
        let read = |script| parse(script, Path::new("/")).unwrap_err();
        assert_eq!(read("echo 'open"), Opaque::Quote);
        assert_eq!(read("ls &&"), Opaque::Structure);
        assert_eq!(read("alias a='rm x'"), Opaque::Dynamic);
    }
}
