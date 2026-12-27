use clap::{Parser, Subcommand};
use std::path::PathBuf;

/// Cursor-style AI coding workspace in Rust.
#[derive(Parser, Debug, Clone)]
#[command(author, version, about = "A sophisticated IDE experience powered by AI.", long_about = None)]
pub struct Cli {
    /// Root directory for the workspace (default: current directory)
    #[arg(short, long, global = true, default_value = ".")]
    pub workspace: PathBuf,

    /// Enables advanced frontier features and experimental models.
    #[arg(long, global = true)]
    pub frontier: bool,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum Commands {
    /// View the current status of the workspace and connected services.
    Status,

    /// Engage in a conversational chat session with the AI model.
    Chat {
        /// The prompt or question to ask the AI.
        prompt: String,
    },

    /// Edit code within a specific file based on instructions.
    Edit {
        /// Path to the file to be edited.
        file: String,
        /// Detailed instruction for the edit (e.g., "Add unit tests here").
        instruction: String,
    },

    /// Interact with the Model Context Protocol (MCP) for advanced model control.
    Mcp {
        #[arg(default_value = "list")]
        action: String,
    },

    /// Manage and select available AI models (pass --discover to probe all local LLM servers).
    Models {
        /// Auto-discover running free local LLM servers (LM Studio, Ollama, Jan, GPT4All, llama.cpp, etc.)
        #[arg(long)]
        discover: bool,
    },

    /// Start an interactive REPL session for quick testing and prototyping.
    Repl,
}


#[cfg(test)]
mod tests {
    use super::*;
    // clap::CommandFactory is unused now, removed the import.

    // Helper function to correctly parse arguments by prepending the binary name
    fn try_parse_and_check(args: &[&str]) -> Cli {
        let full_args = ["veritas-ide"].iter().chain(args.iter()).copied().collect::<Vec<&str>>();
        // We use try_parse_from which handles the argument list correctly, 
        // ensuring "veritas-ide" is treated as argv[0].
        Cli::try_parse_from(full_args).expect("Failed to parse CLI arguments")
    }

    #[test]
    fn test_global_flags_and_help() {
        // Test global flags and ensure parsing works when a subcommand is given.
        let args = ["--workspace", "test_ws", "status"];
        let cli: Cli = try_parse_and_check(&args);

        assert!(cli.workspace.ends_with("test_ws"));
        assert!(!cli.frontier); // Default is false
        match cli.command {
            Commands::Status => assert!(true),
            _ => panic!("Expected Status command"),
        }
    }

    #[test]
    fn test_global_flags_and_frontier() {
        // Test global flags and frontier flag (no 'true' needed)
        let args = ["--workspace", "test_ws", "--frontier", "status"];
        let cli: Cli = try_parse_and_check(&args);

        assert!(cli.workspace.ends_with("test_ws"));
        assert!(cli.frontier); // Should be true when --frontier is present
        match cli.command {
            Commands::Status => assert!(true),
            _ => panic!("Expected Status command"),
        }
    }


    #[test]
    fn test_status_command() {
        // Test Status command with global flags
        let args = ["--workspace", "test_ws", "--frontier", "status"];
        let cli: Cli = try_parse_and_check(&args);

        match cli.command {
            Commands::Status => assert!(true),
            _ => panic!("Expected Status command"),
        }
    }

    #[test]
    fn test_chat_command() {
        // Test Chat command with global flags and prompt
        let args = ["--workspace", "ws", "--frontier", "chat", "Hello world"];
        let cli: Cli = try_parse_and_check(&args);

        match cli.command {
            Commands::Chat { prompt } => {
                assert_eq!(prompt, "Hello world");
            }
            _ => panic!("Expected Chat command"),
        }
    }

    #[test]
    fn test_edit_command() {
        // Test Edit command with global flags and arguments
        let args = ["--workspace", "ws", "--frontier", "edit", "src/main.rs", "Fix bug"];
        let cli: Cli = try_parse_and_check(&args);

        match cli.command {
            Commands::Edit { file, instruction } => {
                assert_eq!(file, "src/main.rs");
                assert_eq!(instruction, "Fix bug");
            }
            _ => panic!("Expected Edit command"),
        }
    }

    #[test]
    fn test_mcp_command() {
        // Test MCP command with global flags and action argument
        let args = ["--workspace", "ws", "--frontier", "mcp", "set"];
        let cli: Cli = try_parse_and_check(&args);

        match cli.command {
            Commands::Mcp { action } => {
                assert_eq!(action, "set");
            }
            _ => panic!("Expected MCP command"),
        }
    }

    #[test]
    fn test_models_command() {
        // Test Models command (no arguments)
        let args = ["--workspace", "ws", "--frontier", "models"];
        let cli: Cli = try_parse_and_check(&args);

        match cli.command {
            Commands::Models { discover } => assert!(!discover),
            _ => panic!("Expected Models command"),
        }
    }

    #[test]
    fn test_repl_command() {
        // Test Repl command (no arguments)
        let args = ["--workspace", "ws", "--frontier", "repl"];
        let cli: Cli = try_parse_and_check(&args);

        match cli.command {
            Commands::Repl => assert!(true),
            _ => panic!("Expected Repl command"),
        }
    }
}
