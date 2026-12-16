use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde_json::json;

use slopdetector::commands;
use slopdetector::discovery::Mode;
use slopdetector::report::{self, VERSION};
use slopdetector::scan::{self, Options};

#[derive(Parser)]
#[command(
    version,
    about = env!("CARGO_PKG_DESCRIPTION"),
    disable_help_subcommand = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    #[command(flatten)]
    scan: ScanArgs,
}

#[derive(Subcommand)]
enum Command {
    /// Scan source files, score quality, and report findings
    Scan(ScanArgs),
    /// Run the CI quality gate
    Ci {
        #[command(flatten)]
        scan: ScanArgs,
        #[arg(long)]
        human: bool,
    },
    /// Preview or apply mechanical fixes
    Fix(FixArgs),
    /// Show which tools and languages are available
    Doctor(ScanArgs),
    /// Create a project configuration
    Init {
        #[arg(default_value = ".")]
        directory: PathBuf,
        #[arg(long)]
        strict: bool,
        #[arg(long)]
        ci: bool,
    },
    /// List diagnostic rules
    Rules {
        #[arg(default_value = ".")]
        directory: PathBuf,
        #[arg(long)]
        json: bool,
        #[arg(long, num_args = 0..=1, default_missing_value = "")]
        search: Option<String>,
    },
    /// Record or prune known findings for CI
    Baseline {
        #[command(subcommand)]
        action: BaselineAction,
    },
    /// Display recent quality scores
    #[command(visible_alias = "trends")]
    Trend {
        #[arg(default_value = ".")]
        directory: PathBuf,
        #[arg(long, short, default_value_t = 20)]
        limit: usize,
    },
    /// Print a project score badge
    ///
    /// The badge is provided by the external Aislop service.
    Badge {
        #[arg(default_value = ".")]
        directory: PathBuf,
        #[arg(long)]
        json: bool,
        #[arg(long, requires = "repo")]
        owner: Option<String>,
        #[arg(long, requires = "owner")]
        repo: Option<String>,
    },
    /// Report the installed version and the remote version of a source checkout
    #[command(visible_alias = "upgrade")]
    Update {
        #[arg(default_value = ".")]
        directory: PathBuf,
    },
    /// Show the installed version
    Version,
    /// Install optional formatting, lint and Python tools in the user data directory
    Tools {
        #[arg(long, group = "tool_group")]
        go: bool,
        #[arg(long, group = "tool_group")]
        dotnet: bool,
        #[arg(long, group = "tool_group")]
        java: bool,
        #[arg(long, group = "tool_group")]
        jvm_security: bool,
    },
    /// List commands and flags
    Commands,
    /// Configure editing hooks and their score baseline
    #[command(visible_alias = "hooks")]
    Hook {
        #[command(subcommand)]
        command: HookCommand,
    },
    /// Install editing hooks
    Install(HookArgs),
    /// Remove editing hooks
    Uninstall(HookArgs),
    /// Review and repair code with a local coding provider
    Agent(Box<AgentArgs>),
    /// Run the MCP server over standard input and output
    Mcp,
}

#[derive(Subcommand)]
enum BaselineAction {
    /// Record findings from a full scan
    Write {
        #[arg(default_value = ".")]
        directory: PathBuf,
    },
    /// Remove entries whose findings are gone
    Prune {
        #[arg(default_value = ".")]
        directory: PathBuf,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Output {
    Json,
    Sarif,
}

#[derive(Clone, Copy, ValueEnum)]
enum RuffMode {
    Packaged,
    Project,
}

#[derive(Args, Clone)]
struct ScanArgs {
    #[arg(default_value = ".")]
    directory: PathBuf,
    #[arg(long, conflicts_with = "staged")]
    changes: bool,
    #[arg(long)]
    staged: bool,
    #[arg(long, requires = "changes")]
    base: Option<String>,
    #[arg(long, short = 'd')]
    verbose: bool,
    #[arg(long, conflicts_with = "sarif")]
    json: bool,
    #[arg(long)]
    sarif: bool,
    #[arg(long, value_enum)]
    format: Option<Output>,
    #[arg(long, value_delimiter = ',')]
    include: Vec<String>,
    #[arg(long, value_delimiter = ',')]
    exclude: Vec<String>,
    #[arg(long, value_delimiter = ',')]
    ignore: Vec<String>,
    #[arg(long)]
    explain_scope: bool,
    #[arg(long)]
    jvm_security: bool,
    #[arg(long, value_enum)]
    ruff: Option<RuffMode>,
    /// Include an external score badge in terminal output
    #[arg(long)]
    share: bool,
}

impl ScanArgs {
    fn output(&self, ci: bool) -> Option<Output> {
        self.format.or(if self.sarif {
            Some(Output::Sarif)
        } else if self.json || ci {
            Some(Output::Json)
        } else {
            None
        })
    }

    fn options(&self) -> Options {
        let mode = if self.staged {
            Mode::Staged
        } else if self.changes {
            Mode::Changes {
                base: self.base.clone(),
            }
        } else {
            Mode::Full
        };
        Options {
            mode,
            include: self.include.clone(),
            exclude: self.exclude.clone(),
            ignore: self.ignore.clone(),
            jvm_security: self.jvm_security,
            ruff: self.ruff.map(|mode| match mode {
                RuffMode::Packaged => "packaged".into(),
                RuffMode::Project => "project".into(),
            }),
            drop_baseline: false,
            explain_scope: self.explain_scope,
        }
    }
}

#[derive(Args)]
struct FixArgs {
    #[arg(default_value = ".")]
    directory: PathBuf,
    #[arg(long)]
    dry_run: bool,
    #[arg(long, conflicts_with = "force")]
    safe: bool,
    #[arg(long, short)]
    force: bool,
    #[arg(long, short = 'p')]
    prompt: bool,
    #[arg(long, conflicts_with = "staged")]
    changes: bool,
    #[arg(long)]
    staged: bool,
    #[arg(long, requires = "changes")]
    base: Option<String>,
    #[arg(long)]
    check: Vec<String>,
    #[arg(long)]
    run_checks: bool,
    #[arg(long)]
    check_timeout: Option<u64>,
    #[arg(long)]
    handoff: Option<String>,
    #[arg(long)]
    claude: bool,
    #[arg(long)]
    codex: bool,
    #[arg(long)]
    opencode: bool,
    #[arg(long)]
    pi: bool,
    #[arg(long)]
    cursor: bool,
    #[arg(long)]
    windsurf: bool,
    #[arg(long)]
    vscode: bool,
    #[arg(long)]
    amp: bool,
    #[arg(long)]
    antigravity: bool,
    #[arg(long)]
    deep_agents: bool,
    #[arg(long)]
    gemini: bool,
    #[arg(long)]
    kimi: bool,
    #[arg(long)]
    warp: bool,
    #[arg(long)]
    aider: bool,
    #[arg(long)]
    goose: bool,
    #[arg(long)]
    crush: bool,
}

#[derive(Subcommand)]
enum HookCommand {
    Install(HookArgs),
    Uninstall(HookArgs),
    Status {
        #[arg(default_value = ".")]
        directory: PathBuf,
    },
    Baseline {
        #[arg(default_value = ".")]
        directory: PathBuf,
    },
    #[command(hide = true)]
    Claude {
        #[arg(long)]
        stop: bool,
        #[arg(long)]
        on_file_changed: bool,
    },
    #[command(hide = true)]
    Cursor,
    #[command(hide = true)]
    Gemini,
}

#[derive(Args, Default)]
struct HookArgs {
    agents: Vec<String>,
    #[arg(long, value_delimiter = ',')]
    agent: Vec<String>,
    #[arg(long, short, conflicts_with = "project")]
    global: bool,
    #[arg(long)]
    project: bool,
    #[arg(long)]
    dry_run: bool,
    #[arg(long)]
    yes: bool,
    #[arg(long)]
    quality_gate: bool,
    #[arg(long)]
    claude: bool,
    #[arg(long)]
    cursor: bool,
    #[arg(long)]
    gemini: bool,
    #[arg(long)]
    pi: bool,
    #[arg(long)]
    codex: bool,
    #[arg(long)]
    windsurf: bool,
    #[arg(long)]
    cline: bool,
    #[arg(long)]
    kilocode: bool,
    #[arg(long)]
    antigravity: bool,
    #[arg(long)]
    copilot: bool,
}

impl HookArgs {
    fn execute(self, remove: bool, out: &mut impl Write) -> Result<i32> {
        let mut agents = self
            .agents
            .into_iter()
            .filter(|item| item != "hooks")
            .collect::<Vec<_>>();
        agents.extend(self.agent);
        agents.extend(
            [
                (self.claude, "claude"),
                (self.cursor, "cursor"),
                (self.gemini, "gemini"),
                (self.pi, "pi"),
                (self.codex, "codex"),
                (self.windsurf, "windsurf"),
                (self.cline, "cline"),
                (self.kilocode, "kilocode"),
                (self.antigravity, "antigravity"),
                (self.copilot, "copilot"),
            ]
            .into_iter()
            .filter(|(selected, _)| *selected)
            .map(|(_, agent)| agent.to_owned()),
        );
        if agents.is_empty() && !self.yes {
            use std::io::IsTerminal;
            if io::stdin().is_terminal() {
                writeln!(out, "Agents: {}", commands::hooks::AGENTS.join(", "))?;
                write!(out, "Choose agents separated by commas: ")?;
                out.flush()?;
                let mut answer = String::new();
                io::stdin().read_line(&mut answer)?;
                agents.extend(
                    answer
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                );
            }
        }
        let mut seen = std::collections::HashSet::new();
        agents.retain(|agent| seen.insert(agent.clone()));
        commands::hooks::install(
            &agents,
            commands::hooks::HookOptions {
                global: self.global,
                dry_run: self.dry_run,
                remove,
                quality_gate: self.quality_gate,
            },
            out,
        )
    }
}

#[derive(Args)]
struct AgentArgs {
    #[command(subcommand)]
    command: Option<AgentCommand>,
    #[arg(default_value = ".")]
    directory: PathBuf,
    #[command(flatten)]
    repair: RepairArgs,
}

#[derive(Args)]
struct RepairArgs {
    #[arg(long)]
    provider: Option<String>,
    #[arg(long, default_value_t = 85)]
    target_score: i32,
    #[arg(long, default_value_t = 3)]
    max_turns: usize,
    #[arg(long, default_value_t = 25)]
    limit: usize,
    #[arg(long)]
    in_place: bool,
    #[arg(long)]
    apply: bool,
    #[arg(long, short)]
    yes: bool,
    #[arg(long)]
    dry_run: bool,
    #[arg(long)]
    no_fix: bool,
    #[arg(long)]
    commit: bool,
    #[arg(long)]
    pr: bool,
    #[arg(long)]
    branch: Option<String>,
    #[arg(long)]
    base: Option<String>,
    #[arg(long)]
    commit_message: Option<String>,
    #[arg(long)]
    title: Option<String>,
    #[arg(long)]
    ready: bool,
    #[arg(long)]
    no_keep_worktree: bool,
    #[arg(long)]
    cleanup: bool,
    #[arg(long)]
    background: bool,
}

impl From<RepairArgs> for commands::agent::RepairOptions {
    fn from(args: RepairArgs) -> Self {
        Self {
            provider: args.provider,
            target_score: args.target_score,
            max_turns: args.max_turns,
            limit: args.limit,
            in_place: args.in_place,
            apply: args.apply,
            yes: args.yes,
            dry_run: args.dry_run,
            no_fix: args.no_fix,
            commit: args.commit,
            pr: args.pr,
            branch: args.branch,
            base: args.base,
            commit_message: args.commit_message,
            title: args.title,
            ready: args.ready,
            no_keep_worktree: args.no_keep_worktree,
            cleanup: args.cleanup,
        }
    }
}

#[derive(Subcommand)]
enum AgentCommand {
    Providers,
    Connect {
        provider: Option<String>,
        #[arg(long)]
        dry_run: bool,
    },
    #[command(visible_alias = "switch")]
    Use {
        provider: Option<String>,
        #[arg(long, default_value = ".")]
        root: PathBuf,
        #[arg(long)]
        dry_run: bool,
    },
    Plan {
        #[arg(default_value = ".")]
        directory: PathBuf,
        #[command(flatten)]
        options: RepairArgs,
    },
    Sessions {
        #[arg(default_value = ".")]
        directory: PathBuf,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    Show {
        session: Option<String>,
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
    Watch {
        session: Option<String>,
        #[arg(long, default_value = ".")]
        root: PathBuf,
        #[arg(long, default_value_t = 500)]
        interval: u64,
    },
    Apply {
        session: Option<String>,
        #[arg(long, default_value = ".")]
        root: PathBuf,
        #[arg(long)]
        dry_run: bool,
        #[arg(long, short)]
        yes: bool,
    },
    Stop {
        session: Option<String>,
        #[arg(long, default_value = ".")]
        root: PathBuf,
        #[arg(long)]
        force: bool,
    },
    Monitor {
        #[command(subcommand)]
        action: Option<MonitorCommand>,
        #[arg(default_value = ".")]
        directory: PathBuf,
        #[arg(long)]
        once: bool,
        #[arg(long, default_value_t = 2000)]
        interval: u64,
        #[arg(long, default_value_t = 500)]
        debounce: u64,
        #[arg(long)]
        repair: bool,
        #[arg(long)]
        in_place: bool,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long, conflicts_with = "once")]
        background: bool,
    },
}

#[derive(Subcommand)]
enum MonitorCommand {
    List {
        #[arg(default_value = ".")]
        directory: PathBuf,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    Show {
        monitor: Option<String>,
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
    Stop {
        monitor: Option<String>,
        #[arg(long, default_value = ".")]
        root: PathBuf,
        #[arg(long)]
        force: bool,
    },
}

fn restart_args() -> Vec<std::ffi::OsString> {
    std::env::args_os()
        .skip(1)
        .filter(|arg| arg != "--background")
        .collect()
}

fn execute_agent(args: AgentArgs, out: &mut impl Write) -> Result<i32> {
    use commands::agent;
    match args.command {
        None if args.repair.background && !args.repair.dry_run => {
            if args.repair.apply && !args.repair.yes {
                bail!("A background apply requires --yes");
            }
            commands::background::start(&args.directory, "repair", restart_args(), out)
        }
        None => agent::repair(&args.directory, args.repair.into(), out),
        Some(AgentCommand::Providers) => agent::providers(out),
        Some(AgentCommand::Connect { provider, dry_run }) => {
            agent::connect(provider.as_deref(), dry_run, out)
        }
        Some(AgentCommand::Use {
            provider,
            root,
            dry_run,
        }) => agent::use_provider(&root, provider.as_deref(), dry_run, out),
        Some(AgentCommand::Plan { directory, options }) => {
            let mut options = agent::RepairOptions::from(options);
            options.dry_run = true;
            agent::repair(&directory, options, out)
        }
        Some(AgentCommand::Sessions { directory, limit }) => {
            agent::sessions(&directory, limit, out)
        }
        Some(AgentCommand::Show { session, root }) => {
            agent::show(&root, session.as_deref(), false, 500, out)
        }
        Some(AgentCommand::Watch {
            session,
            root,
            interval,
        }) => agent::show(&root, session.as_deref(), true, interval, out),
        Some(AgentCommand::Apply {
            session,
            root,
            dry_run,
            yes,
        }) => agent::apply(&root, session.as_deref(), dry_run, yes, out),
        Some(AgentCommand::Stop {
            session,
            root,
            force,
        }) => commands::background::stop(&root, "repair", session.as_deref(), force, out),
        Some(AgentCommand::Monitor {
            action: Some(action),
            ..
        }) => match action {
            MonitorCommand::List { directory, limit } => {
                commands::background::list(&directory, "monitor", limit, out)
            }
            MonitorCommand::Show { monitor, root } => {
                commands::background::show(&root, "monitor", monitor.as_deref(), out)
            }
            MonitorCommand::Stop {
                monitor,
                root,
                force,
            } => commands::background::stop(&root, "monitor", monitor.as_deref(), force, out),
        },
        Some(AgentCommand::Monitor {
            directory,
            background: true,
            repair,
            in_place,
            ..
        }) => {
            if repair && !in_place {
                bail!("Monitor repair requires --in-place");
            }
            commands::background::start(&directory, "monitor", restart_args(), out)
        }
        Some(AgentCommand::Monitor {
            directory,
            once,
            interval,
            debounce,
            repair,
            in_place,
            provider,
            ..
        }) => agent::monitor(
            &directory,
            agent::MonitorOptions {
                once,
                interval,
                debounce,
                repair,
                in_place,
                provider,
            },
            out,
        ),
    }
}

fn main() -> std::process::ExitCode {
    let Cli { command, scan } = Cli::parse();
    match execute(command, scan, &mut io::stdout().lock()) {
        Ok(code) => std::process::ExitCode::from(u8::try_from(code).unwrap_or(1)),
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe) =>
        {
            std::process::ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error:#}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn execute(command: Option<Command>, scan: ScanArgs, out: &mut impl Write) -> Result<i32> {
    use std::io::IsTerminal;
    match command {
        None if std::env::args_os().len() == 1
            && io::stdin().is_terminal()
            && io::stdout().is_terminal() =>
        {
            interactive(scan, out)
        }
        None => run_scan(scan, false, false, out),
        Some(Command::Scan(args)) => run_scan(args, false, false, out),
        Some(Command::Ci { scan, human }) => run_scan(scan, true, human, out),
        Some(Command::Doctor(args)) => {
            commands::doctor(&args.directory, args.options(), args.json, out)
        }
        Some(Command::Rules {
            directory,
            json,
            search,
        }) => commands::rules(&directory, json, search.as_deref(), out),
        Some(Command::Init {
            directory,
            strict,
            ci,
        }) => commands::init(&directory, strict, ci, out),
        Some(Command::Baseline { action }) => match action {
            BaselineAction::Write { directory } => commands::baseline(&directory, false, out),
            BaselineAction::Prune { directory } => commands::baseline(&directory, true, out),
        },
        Some(Command::Trend { directory, limit }) => commands::trend(&directory, limit, out),
        Some(Command::Badge {
            directory,
            json,
            owner,
            repo,
        }) => commands::badge(&directory, json, owner.as_deref().zip(repo.as_deref()), out),
        Some(Command::Update { directory }) => commands::update(&directory, out),
        Some(Command::Version) => {
            writeln!(out, "{VERSION}")?;
            Ok(0)
        }
        Some(Command::Tools {
            go,
            dotnet,
            java,
            jvm_security,
        }) => {
            use commands::Installation;
            let mode = if go {
                Installation::Go
            } else if dotnet {
                Installation::Dotnet
            } else if java {
                Installation::Java
            } else if jvm_security {
                Installation::JvmSecurity
            } else {
                Installation::Standard
            };
            commands::install_tools(mode, out)
        }
        Some(Command::Commands) => {
            use clap::CommandFactory;
            Cli::command().write_long_help(out)?;
            Ok(0)
        }
        Some(Command::Fix(args)) => {
            let selected = args.handoff.or_else(|| {
                [
                    (args.claude, "claude"),
                    (args.codex, "codex"),
                    (args.cursor, "cursor"),
                    (args.windsurf, "windsurf"),
                    (args.vscode, "vscode"),
                    (args.amp, "amp"),
                    (args.antigravity, "antigravity"),
                    (args.deep_agents, "deep-agents"),
                    (args.gemini, "gemini"),
                    (args.kimi, "kimi"),
                    (args.opencode, "opencode"),
                    (args.warp, "warp"),
                    (args.aider, "aider"),
                    (args.goose, "goose"),
                    (args.pi, "pi"),
                    (args.crush, "crush"),
                ]
                .into_iter()
                .find(|(enabled, _)| *enabled)
                .map(|(_, agent)| agent.to_owned())
            });
            if args.dry_run && selected.is_some() {
                bail!("--dry-run cannot be combined with an agent handoff");
            }
            let mode = if args.staged {
                Mode::Staged
            } else if args.changes {
                Mode::Changes { base: args.base }
            } else {
                Mode::Full
            };
            let code = commands::fix(
                &args.directory,
                commands::FixOptions {
                    mode: mode.clone(),
                    dry_run: args.dry_run,
                    safe: args.safe,
                    force: args.force,
                    prompt: args.prompt,
                    checks: args.check,
                    run_checks: args.run_checks,
                    check_timeout_ms: args.check_timeout,
                },
                out,
            )?;
            if code == 0
                && !args.dry_run
                && let Some(provider) = selected.as_deref()
            {
                let report = scan::prepare(
                    &args.directory,
                    Options {
                        mode,
                        ..Options::default()
                    },
                )?
                .run();
                commands::agent::handoff(&args.directory, provider, &report, out)?;
            }
            Ok(code)
        }
        Some(Command::Mcp) => commands::mcp(io::stdin().lock(), out),
        Some(Command::Hook { command }) => match command {
            HookCommand::Install(args) => args.execute(false, out),
            HookCommand::Uninstall(args) => args.execute(true, out),
            HookCommand::Status { directory } => commands::hooks::status(&directory, out),
            HookCommand::Baseline { directory } => commands::hooks::capture(&directory, out),
            HookCommand::Claude {
                stop,
                on_file_changed,
            } => {
                commands::hooks::callback("claude", stop, on_file_changed, io::stdin().lock(), out)
            }
            HookCommand::Cursor => {
                commands::hooks::callback("cursor", false, false, io::stdin().lock(), out)
            }
            HookCommand::Gemini => {
                commands::hooks::callback("gemini", false, false, io::stdin().lock(), out)
            }
        },
        Some(Command::Install(args)) => args.execute(false, out),
        Some(Command::Uninstall(args)) => args.execute(true, out),
        Some(Command::Agent(args)) => execute_agent(*args, out),
    }
}

fn interactive(scan: ScanArgs, out: &mut impl Write) -> Result<i32> {
    let directory = &scan.directory;
    loop {
        writeln!(out, "{} {VERSION}", env!("CARGO_PKG_NAME"))?;
        writeln!(
            out,
            "1 Scan   2 Fix   3 Repair agent   4 Doctor   5 Setup   6 Rules   7 Install hooks   8 Hook status   Q Quit"
        )?;
        write!(out, "> ")?;
        out.flush()?;
        let mut action = String::new();
        if io::stdin().read_line(&mut action)? == 0 {
            return Ok(0);
        }
        let status = match action.trim().to_ascii_lowercase().as_str() {
            "1" | "scan" => run_scan(scan.clone(), false, false, out),
            "2" | "fix" => commands::fix(
                directory,
                commands::FixOptions {
                    mode: Mode::Full,
                    dry_run: false,
                    safe: true,
                    force: false,
                    prompt: false,
                    checks: Vec::new(),
                    run_checks: false,
                    check_timeout_ms: None,
                },
                out,
            ),
            "3" | "agent" => {
                commands::agent::repair(directory, commands::agent::RepairOptions::default(), out)
            }
            "4" | "doctor" => commands::doctor(directory, Options::default(), false, out),
            "5" | "setup" => commands::init(directory, false, false, out),
            "6" | "rules" => commands::rules(directory, false, None, out),
            "7" => HookArgs::default().execute(false, out),
            "8" => commands::hooks::status(directory, out),
            "q" | "quit" | "exit" => return Ok(0),
            _ => {
                writeln!(out, "Enter a number or Q.")?;
                continue;
            }
        };
        match status {
            Ok(code) if code != 0 => writeln!(out, "Exit code {code}")?,
            Err(error) => writeln!(out, "{error:#}")?,
            _ => {}
        }
    }
}

fn run_scan(args: ScanArgs, ci: bool, human: bool, out: &mut impl Write) -> Result<i32> {
    let output = args.output(ci && !human);
    if args.explain_scope && output == Some(Output::Sarif) {
        bail!("Scope explanation supports terminal or JSON output");
    }
    let prepared = match scan::prepare(Path::new(&args.directory), args.options()) {
        Ok(prepared) => prepared,
        Err(error) if output.is_some() => {
            report::write_json(&json!({"error": format!("{error:#}")}), out)?;
            return Ok(1);
        }
        Err(error) => return Err(error),
    };
    if args.explain_scope {
        let result = slopdetector::discovery::explain(
            &prepared.root,
            &prepared.config,
            &prepared.scope,
            &prepared.mode,
        );
        if output.is_some() {
            report::write_json(&result, out)?;
        } else {
            writeln!(out, "Scope: {}", prepared.mode.label())?;
            writeln!(
                out,
                "{} production files, {} tests, {} unsupported",
                prepared.scope.files.len(),
                prepared.scope.test_files.len(),
                prepared.scope.coverage.unsupported_files
            )?;
            if args.verbose {
                writeln!(out, "{}", serde_json::to_string_pretty(&result["samples"])?)?;
            }
        }
        return Ok(0);
    }
    let result = prepared.run();
    match output {
        Some(Output::Json) => report::write_json(&result, &mut *out)?,
        Some(Output::Sarif) => report::write_json(&result.sarif(), &mut *out)?,
        None => {
            result.write_human(out, args.verbose)?;
            if !ci {
                commands::record_history(&prepared, &result);
            }
        }
    }
    if args.share && output.is_none() {
        commands::badge(&prepared.root, false, None, out)?;
    }
    Ok(prepared.exit_code(&result))
}
