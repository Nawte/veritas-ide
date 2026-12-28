//! Dependency-free shell completion generation from the CLI definitions.
use clap::{Command, CommandFactory};
use std::collections::BTreeMap;
use std::fmt::Write as _;

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Shell {
    Powershell,
    Bash,
    Zsh,
    Fish,
}

#[derive(Default)]
struct Node {
    words: Vec<String>,
}

fn walk(cmd: &Command, path: &str, nodes: &mut BTreeMap<String, Node>) {
    let mut node = Node::default();
    for sub in cmd.get_subcommands() {
        if sub.is_hide_set() {
            continue;
        }
        let name = sub.get_name().to_string();
        node.words.push(name.clone());
        let child = if path.is_empty() { name } else { format!("{} {}", path, name) };
        walk(sub, &child, nodes);
    }
    for arg in cmd.get_arguments() {
        if arg.is_hide_set() {
            continue;
        }
        if let Some(long) = arg.get_long() {
            node.words.push(format!("--{}", long));
        }
        if let Some(short) = arg.get_short() {
            node.words.push(format!("-{}", short));
        }
        for value in arg.get_possible_values() {
            if !value.is_hide_set() {
                node.words.push(value.get_name().to_string());
            }
        }
    }
    if path == "undo" {
        node.words.extend(["list".into(), "last".into()]);
    }
    if path == "mcp" {
        node.words.extend(["list".into(), "presets".into(), "tools".into(), "enable".into(), "disable".into(), "--global".into()]);
    }
    if path == "mcp enable" || path == "mcp disable" {
        node.words.extend(crate::mcp_presets::MCP_PRESETS.iter().map(|p| p.name.to_string()));
        node.words.push("--global".into());
    }
    if path == "config get" || path == "config set" {
        node.words.extend([
            "local.base_url", "local.model", "local.timeout_secs",
            "curated_api.enabled", "curated_api.base_url", "curated_api.api_key", "curated_api.specialty",
            "ci.context_budget_chars",
            "privacy.data_sharing", "privacy.setup_completed",
            "frontier.default_provider", "frontier.openai_key", "frontier.anthropic_key",
            "frontier.xai_key", "frontier.gemini_key", "mcp_servers",
        ].into_iter().map(String::from));
    }
    node.words.push("--help".into());
    let mut seen = std::collections::HashSet::new();
    node.words.retain(|w| seen.insert(w.clone()));
    nodes.insert(path.to_string(), node);
}

pub fn command_tree() -> Command {
    let mut tree = crate::cli::Cli::command();
    let portable = crate::portable_cli::PortableCli::command();
    for sub in portable.get_subcommands() {
        tree = tree.subcommand(sub.clone());
    }
    let ide = crate::ide_cli::IdeCli::command();
    for sub in ide.get_subcommands() {
        tree = tree.subcommand(sub.clone());
    }
    tree.subcommand(
        Command::new("agent")
            .about("Run the coding agent")
            .arg(clap::Arg::new("config").long("config").action(clap::ArgAction::Set))
            .arg(clap::Arg::new("allow-write").long("allow-write").action(clap::ArgAction::SetTrue))
            .arg(clap::Arg::new("allow-shell").long("allow-shell").action(clap::ArgAction::SetTrue))
            .arg(clap::Arg::new("allow-mcp").long("allow-mcp").action(clap::ArgAction::SetTrue))
            .arg(clap::Arg::new("dry-run").long("dry-run").action(clap::ArgAction::SetTrue))
    )
}

pub fn generate(shell: Shell) -> String {
    let mut nodes = BTreeMap::new();
    walk(&command_tree(), "", &mut nodes);
    let paths: Vec<String> = nodes.keys().filter(|k| !k.is_empty())
        .map(|k| format!("'{}'", k)).collect();
    let mut out = String::new();
    match shell {
        Shell::Bash | Shell::Zsh => {
            if shell == Shell::Zsh {
                out.push_str("#compdef veritas-ide\n");
            }
            out.push_str("_veritas_ide() {\n");
            if shell == Shell::Bash {
                out.push_str("  local -a tokens=(\"@@D{COMP_WORDS[@]}\")\n  local count=$COMP_CWORD\n");
            } else {
                out.push_str("  setopt localoptions ksharrays\n  local -a tokens=(\"@@D{words[@]}\")\n  local count=$((CURRENT - 1))\n");
            }
            out.push_str(r#"  local state="" word="" next="" options="" current_word="" child=""
  local i skip=0
  for ((i=1; i<count; i++)); do
    word="@@D{tokens[i]}"
    if (( skip )); then skip=0; continue; fi
    case "$word" in --workspace|-w) skip=1; continue;; esac
    if [[ -n "$state" ]]; then next="$state $word"; else next="$word"; fi
"#);
            let _ = writeln!(out, "    case \"$next\" in\n      {}) state=\"$next\";;\n    esac", paths.join("|"));
            out.push_str("  done\n  case \"$state\" in\n");
            for (path, node) in &nodes {
                let _ = writeln!(out, "    '{}') options=\"{}\";;", path, node.words.join(" "));
            }
            out.push_str("  esac\n  current_word=\"@@D{tokens[count]}\"\n");
            if shell == Shell::Bash {
                out.push_str(r#"  COMPREPLY=( $(compgen -W "$options" -- "$current_word") )
  if (( @@D{#COMPREPLY[@]} == 0 )); then
    while IFS= read -r child; do COMPREPLY+=("$child"); done < <(compgen -f -- "$current_word")
  fi
}
complete -o filenames -F _veritas_ide veritas-ide veritas-ide.exe
"#);
            } else {
                out.push_str(r#"  local -a candidates
  candidates=(@@D{=options})
  compadd -- $candidates
  _files
}
if [ "$funcstack[1]" = "_veritas_ide" ]; then
  _veritas_ide "$@"
else
  compdef _veritas_ide veritas-ide
fi
"#);
            }
        }
        Shell::Fish => {
            out.push_str(r#"function __veritas_state
  set -l tokens (commandline -opc)
  set -l state ''
  set -l skip 0
  for word in $tokens[2..-1]
    if test $skip -eq 1
      set skip 0
      continue
    end
    if contains -- $word --workspace -w
      set skip 1
      continue
    end
    set -l next $word
    if test -n "$state"
      set next "$state $word"
    end
    switch "$next"
"#);
            let _ = writeln!(out, "      case {}\n        set state $next", paths.join(" "));
            out.push_str("    end\n  end\n  test \"$state\" = \"$argv[1]\"\nend\ncomplete -c veritas-ide -f\n");
            for (path, node) in &nodes {
                let _ = writeln!(
                    out,
                    "complete -c veritas-ide -n \"__veritas_state '{}'\" -a '{}'",
                    path,
                    node.words.join(" ")
                );
            }
            out.push_str("complete -c veritas-ide -F\n");
        }
        Shell::Powershell => {
            out.push_str(r#"Register-ArgumentCompleter -Native -CommandName veritas-ide,veritas-ide.exe -ScriptBlock {
  param($wordToComplete, $commandAst, $cursorPosition)
  $options = @{
"#);
            for (path, node) in &nodes {
                let words = node.words.iter().map(|w| format!("'{}'", w)).collect::<Vec<_>>().join(",");
                let _ = writeln!(out, "    '{}' = @({})", path, words);
            }
            out.push_str(r#"  }
  $state = ''
  $skip = $false
  $elements = @($commandAst.CommandElements)
  for ($i = 1; $i -lt $elements.Count; $i++) {
    $element = $elements[$i]
    if ($element.Extent.EndOffset -ge $cursorPosition) { break }
    $word = $element.Extent.Text
    if ($skip) { $skip = $false; continue }
    if ($word -eq '--workspace' -or $word -eq '-w') { $skip = $true; continue }
    if ($state) { $next = "$state $word" } else { $next = $word }
    if ($options.ContainsKey($next)) { $state = $next }
  }
  foreach ($option in $options[$state]) {
    if ($option -like "$wordToComplete*") {
      [System.Management.Automation.CompletionResult]::new($option, $option, 'ParameterValue', $option)
    }
  }
}
"#);
        }
    }
    out.replace("@@D", "$")
}
