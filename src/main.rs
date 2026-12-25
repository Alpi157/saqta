mod capture;
mod classify;
mod claude;
mod codex;
mod database;
mod doctor;
mod exec;
mod filter;
mod finals;
mod gc;
mod git;
#[cfg(debug_assertions)]
mod harness;
mod hold;
mod hook;
mod install;
mod journal;
mod liveness;
mod lookup;
mod notices;
mod output;
mod paths;
mod regenerable;
mod restore;
mod rotation;
mod rules;
mod sessions;
mod stats;
mod supervisor;
mod sys;

/// This build's version, from Cargo.toml.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The integration that --claude or --codex names.
fn agent(m: &clap::ArgMatches) -> Option<&'static install::Registry> {
    if m.get_flag("claude") {
        Some(&install::CLAUDE)
    } else if m.get_flag("codex") {
        Some(&install::CODEX)
    } else {
        None
    }
}

/// The command line. Every command, argument and option has a description, in
/// the words of docs/reference/commands.md.
fn cli() -> clap::Command {
    let cli = clap::Command::new("saqta")
        .about("Run coding agent commands so that you can undo them")
        .version(VERSION)
        .subcommand_required(true)
        .subcommand(
            clap::Command::new("doctor")
                .about("Check whether this machine and project can be protected")
                .arg(
                    clap::Arg::new("json")
                        .long("json")
                        .help("Print checks and advice as JSON")
                        .action(clap::ArgAction::SetTrue),
                ),
        )
        .subcommand(
            clap::Command::new("exec")
                .about("Run a shell string or a program under Saqta")
                .arg(
                    clap::Arg::new("session")
                        .long("session")
                        .value_name("ID")
                        .help("Group commands into one agent session"),
                )
                .arg(
                    clap::Arg::new("shell")
                        .long("shell")
                        .value_name("PATH")
                        .help("Shell for -c strings (default: /bin/sh)")
                        .value_parser(clap::value_parser!(std::ffi::OsString))
                        .requires("command"),
                )
                .arg(
                    clap::Arg::new("command")
                        .short('c')
                        .value_name("STRING")
                        .help("Run STRING with the shell")
                        .allow_hyphen_values(true)
                        .value_parser(clap::value_parser!(std::ffi::OsString)),
                )
                .arg(
                    clap::Arg::new("argv")
                        .value_names(["PROGRAM", "ARGS"])
                        .help("Program and arguments to run directly, found through PATH")
                        .num_args(1..)
                        .trailing_var_arg(true)
                        .conflicts_with("command")
                        .value_parser(clap::value_parser!(std::ffi::OsString)),
                ),
        )
        .subcommand(
            clap::Command::new("log")
                .about("List recent commands")
                .arg(
                    clap::Arg::new("number")
                        .short('n')
                        .value_name("N")
                        .help("Maximum number of commands to list")
                        .default_value("20")
                        .value_parser(clap::value_parser!(usize)),
                )
                .arg(
                    clap::Arg::new("json")
                        .long("json")
                        .help("Print the command log as JSON")
                        .action(clap::ArgAction::SetTrue),
                ),
        )
        .subcommand(
            clap::Command::new("show")
                .about("Show everything a command did and the versions Saqta kept")
                .arg(
                    clap::Arg::new("id")
                        .value_name("ID")
                        .help("The command to show")
                        .required(true)
                        .value_parser(clap::value_parser!(u64)),
                )
                .arg(
                    clap::Arg::new("json")
                        .long("json")
                        .help("Print the changes as JSON")
                        .action(clap::ArgAction::SetTrue),
                ),
        )
        .subcommand(
            clap::Command::new("undo")
                .arg(
                    clap::Arg::new("resume")
                        .long("resume")
                        .help("Finish an undo, or an automatic restore, that stopped partway")
                        .action(clap::ArgAction::SetTrue),
                )
                .about("Put back what a command changed, created or deleted")
                .arg(
                    clap::Arg::new("id")
                        .value_name("ID")
                        .help("The command to undo")
                        .required(true)
                        .value_parser(clap::value_parser!(u64)),
                )
                .arg(
                    clap::Arg::new("dry-run")
                        .long("dry-run")
                        .help("Show the conflicts and what undo would do, and change nothing")
                        .action(clap::ArgAction::SetTrue),
                )
                .arg(
                    clap::Arg::new("force")
                        .long("force")
                        .help("Undo despite newer versions, moving each to the undo folder first")
                        .action(clap::ArgAction::SetTrue),
                )
                .arg(
                    clap::Arg::new("verbose")
                        .long("verbose")
                        .help("List every change, not up to ten examples")
                        .action(clap::ArgAction::SetTrue),
                ),
        );
    let cli = cli
        .subcommand(
            clap::Command::new("release")
                .about("Apply the versions Saqta held back, as a command you can undo")
                .arg(
                    clap::Arg::new("id")
                        .value_name("ID")
                        .help("The command whose held versions to apply")
                        .required(true)
                        .value_parser(clap::value_parser!(u64)),
                ),
        )
        .subcommand(
            clap::Command::new("dismiss")
                .about("Close a hold and leave your files as they are")
                .arg(
                    clap::Arg::new("id")
                        .value_name("ID")
                        .help("The command whose hold to close")
                        .required(true)
                        .value_parser(clap::value_parser!(u64)),
                ),
        )
        .subcommand(
            clap::Command::new("status")
                .about("Show protected projects, open holds and recent commands"),
        )
        .subcommand(
            clap::Command::new("stats")
                .about("Print counts for a feedback form: no paths, names or command text")
                .arg(
                    clap::Arg::new("json")
                        .long("json")
                        .help("Print the same counts as JSON")
                        .action(clap::ArgAction::SetTrue),
                ),
        )
        .subcommand(
            clap::Command::new("gc")
                .about("Clean up old kept versions")
                .arg(
                    clap::Arg::new("dry-run")
                        .long("dry-run")
                        .help("List what would be removed, and remove nothing")
                        .action(clap::ArgAction::SetTrue),
                )
                .arg(
                    clap::Arg::new("older-than")
                        .long("older-than")
                        .value_name("DURATION")
                        .help("Remove commands older than this, such as 7d or 12h")
                        .default_value("7d"),
                )
                .arg(
                    clap::Arg::new("max-size")
                        .long("max-size")
                        .value_name("SIZE")
                        .help("Then remove the oldest commands until the store is under this size, such as 5GB")
                        .default_value("5GB"),
                )
                .arg(
                    clap::Arg::new("json")
                        .long("json")
                        .help("Print the plan and byte totals as JSON")
                        .action(clap::ArgAction::SetTrue),
                )
                .arg(
                    clap::Arg::new("auto")
                        .long("auto")
                        .help("Run the cleanup that Saqta starts by itself")
                        .hide(true)
                        .action(clap::ArgAction::SetTrue),
                )
                .arg(
                    clap::Arg::new("daily")
                        .long("daily")
                        .help("Run the daily cleanup too")
                        .hide(true)
                        .requires("auto")
                        .action(clap::ArgAction::SetTrue),
                ),
        );
    let agents = |command: clap::Command, claude: &'static str, codex: &'static str| {
        command
            .arg(
                clap::Arg::new("claude")
                    .long("claude")
                    .help(claude)
                    .action(clap::ArgAction::SetTrue)
                    .conflicts_with("codex"),
            )
            .arg(
                clap::Arg::new("codex")
                    .long("codex")
                    .help(codex)
                    .action(clap::ArgAction::SetTrue),
            )
            .arg(
                clap::Arg::new("project")
                    .value_name("PROJECT")
                    .help("A folder in the project's git repository (default: the current one)")
                    .value_parser(clap::value_parser!(std::path::PathBuf)),
            )
    };
    cli.subcommand(agents(
        clap::Command::new("init").about("Protect one project's agent commands"),
        "Set up Claude Code (the default)",
        "Set up Codex",
    ))
    .subcommand(
        agents(
            clap::Command::new("uninstall")
                .about("Remove Saqta from one project, or from every project"),
            "Remove only the Claude Code setup",
            "Remove only the Codex setup",
        )
        .arg(
            clap::Arg::new("all")
                .long("all")
                .help("Remove Saqta from every project it was set up in")
                .action(clap::ArgAction::SetTrue)
                .conflicts_with_all(["claude", "codex", "project"]),
        ),
    )
}

fn main() {
    #[cfg(debug_assertions)]
    if std::env::args_os().nth(1).is_some_and(|s| s == "__harness") {
        let result = harness::run();
        if let Err(e) = &result {
            eprintln!("harness: {e:#}");
        }
        std::process::exit(if result.is_ok() { 0 } else { 125 });
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|s| s == "__supervisor")
    {
        let code = supervisor::internal(std::env::args_os().skip(2).collect()).unwrap_or(125);
        sys::exit(code);
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|s| s == "__claude-shell")
    {
        // Same signal and exit handling as `saqta exec`.
        match claude::shell::run(std::env::args_os().skip(2).collect()) {
            Ok(code) => std::process::exit(code),
            Err(e) => {
                eprintln!("saqta: {e:#}");
                std::process::exit(125);
            }
        }
    }
    if std::env::args_os().nth(1).is_some_and(|s| s == "hook") {
        sys::ignore_sigpipe();
        if std::env::args_os().nth(2).is_some_and(|s| s == "claude") {
            claude::hook::run();
        } else {
            hook::run();
        }
        return;
    }
    let undo = std::env::args_os().nth(1).is_some_and(|s| {
        s == "undo"
            || s == "release"
            || s == "dismiss"
            || s == "gc"
            || s == "init"
            || s == "uninstall"
    });
    if undo {
        sys::ignore_sigpipe();
    } else if std::env::args_os().nth(1).is_none_or(|s| s != "exec") {
        sys::default_sigpipe();
    }
    let m = cli().get_matches();
    let result = match m.subcommand() {
        Some(("status", _)) => codex::status(),
        Some(("gc", m)) if m.get_flag("auto") => gc::auto(m.get_flag("daily")),
        Some(("gc", m)) => gc::run(
            m.get_flag("dry-run"),
            m.get_one::<String>("older-than")
                .map_or("7d", String::as_str),
            m.get_one::<String>("max-size")
                .map_or("5GB", String::as_str),
            m.get_flag("json"),
        ),
        Some(("init", m)) => {
            install::init(agent(m).unwrap_or(&install::CLAUDE), m.get_one("project"))
        }
        Some(("uninstall", m)) if m.get_flag("all") => install::uninstall_all(),
        Some(("uninstall", m)) => install::uninstall_project(agent(m), m.get_one("project")),
        Some(("stats", m)) => stats::run(m.get_flag("json")),
        Some(("doctor", m)) => doctor::run(m.get_flag("json")),
        Some(("exec", m)) => exec::run(m),
        Some(("log", m)) => journal::log(
            m.get_one::<usize>("number").copied().unwrap_or(20),
            m.get_flag("json"),
        ),
        Some(("show", m)) => journal::show(
            m.get_one::<u64>("id").copied().unwrap_or(0),
            m.get_flag("json"),
        ),
        Some(("release", m)) => hold::release(m.get_one::<u64>("id").copied().unwrap_or(0)),
        Some(("dismiss", m)) => hold::dismiss(m.get_one::<u64>("id").copied().unwrap_or(0)),
        Some(("undo", m)) => restore::run(
            m.get_one::<u64>("id").copied().unwrap_or(0),
            m.get_flag("dry-run"),
            m.get_flag("force"),
            m.get_flag("verbose"),
            m.get_flag("resume"),
        ),
        _ => Ok(125),
    };
    if result.is_ok()
        && matches!(
            m.subcommand_name(),
            Some("log" | "show" | "status" | "undo")
        )
        && !m
            .subcommand()
            .is_some_and(|(_, s)| s.try_get_one::<bool>("dry-run").ok().flatten() == Some(&true))
    {
        gc::maybe_gc();
    }
    match result {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            if undo {
                output::Progress::new(std::io::stderr()).line(format_args!("saqta: {e:#}"));
            } else {
                eprintln!("saqta: {e:#}");
            }
            std::process::exit(125);
        }
    }
}

#[cfg(test)]
mod tests {
    /// Hidden options too: a gap is easy to miss when nothing shows it.
    #[test]
    fn every_command_and_argument_has_help() {
        fn check(command: &clap::Command, path: &str) {
            let described = |text: Option<&clap::builder::StyledStr>| {
                text.is_some_and(|text| !text.to_string().trim().is_empty())
            };
            assert!(described(command.get_about()), "{path} has no description");
            for argument in command.get_arguments() {
                assert!(
                    described(argument.get_help()),
                    "{path}: {} has no help",
                    argument.get_id()
                );
            }
            for sub in command.get_subcommands() {
                check(sub, &format!("{path} {}", sub.get_name()));
            }
        }
        let mut cli = super::cli();
        cli.build();
        check(&cli, "saqta");
        assert!(cli.get_subcommands().count() > 12);
    }
}
