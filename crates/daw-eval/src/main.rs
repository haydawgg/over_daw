//! `overdaw-beat-eval`: measure how well models make beats with the OverDAW
//! co-producer tools. See `docs/mcp/beat-evals.md`.

mod cases;
mod compare;
mod listen;
#[cfg(test)]
mod production;
mod revisions;
mod run;
mod serve;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use daw_core::Project;
use daw_mcp::tools::eval::Brief;
use daw_mcp::tools::headless::HeadlessHost;

use cases::CaseFile;
use run::{Agent, RunOptions};

const HELP: &str = "\
overdaw-beat-eval: measure how well models make beats with OverDAW's co-producer tools.

USAGE
  overdaw-beat-eval run [options]        Give each case to a model, then score the result
  overdaw-beat-eval revise [options]     Test multi-turn revisions (--seed, --runs, --agent or --agent-cmd)
  overdaw-beat-eval listen [options]     Test what a model can tell about sound
  overdaw-beat-eval score PROJECT        Score a saved project (.overdaw.json)
  overdaw-beat-eval compare A B          Compare two evals (folders or summary.json files)
  overdaw-beat-eval cases                List the cases
  overdaw-beat-eval serve --project P    Run the headless MCP server on stdio

RUN OPTIONS
  --agent claude          Claude Code in print mode (explicit opt-in)
  --agent-cmd TEMPLATE    Any CLI instead. Placeholders, already shell-quoted:
                          {prompt} {prompt_file} {mcp_config} {server} {dir} {model}
  --model NAME            Model for the agent
  --agent-arg ARG         Extra argument for Claude Code (repeatable)
  --cases FILE            Case file (default: the bundled eval/beats/cases.json)
  --case ID               Only this case (repeatable)
  --runs N                Runs per case (default 1; use 3+ to compare changes)
  --timeout SECS          Per run (default 900)
  --out DIR               Results folder (default beat-eval)
  --label NAME            Subfolder for this eval (default run-<unix time>)
  --samples DIR           Sample folder for search_samples (repeatable)
  --no-audio              Skip the bounce and the mix checks

LISTEN OPTIONS
  --agent, --agent-cmd, --model, --agent-arg, --runs, --timeout (default 600), --label
                          As for run. Each run is one question per version
  --pictures both|on|off  With view_audio pictures, without, or both (default)
  --case ID               Only this question (repeatable): bass-gap,
                          missing-backbeat, late-bass, bass-note, melody-shape,
                          pad-brightness, hat-rhythm, pad-width
  --seed N                Which songs to generate (default 1)
  --out DIR               Results folder (default listen-eval)

SCORE OPTIONS
  --case ID [--cases FILE]   Use that case's brief
  --brief JSON               Or give one, e.g. '{\"genre\":\"trap\",\"key\":\"F minor\"}'
  --session FILE             A serve session.json, for the process checks
  --summary FILE             The model's closing message, checked against the project
  --no-audio                 Skip the bounce and the mix checks

SERVE OPTIONS
  --project FILE          Where the project is saved after every edit. A song
                          already there is opened and continued
  --start empty|demo|FILE Starting project for a new --project FILE (default
                          empty). Refused if FILE already holds another song
  --samples DIR           Sample folder for search_samples (repeatable)
  --share-images          Let view_audio send pictures of the sound
  --log FILE              One JSON line per tool call
  --session FILE          Session summary, rewritten after every call
                          Keep both output files separate from each other,
                          the project and the source song.
";

/// Parsed `--name value` options, switches and positional arguments.
struct Args {
    positional: Vec<String>,
    options: Vec<(String, String)>,
    switches: Vec<String>,
}

impl Args {
    fn parse(argv: &[String], options: &[&str], switches: &[&str]) -> Result<Self, String> {
        let mut a = Args {
            positional: Vec::new(),
            options: Vec::new(),
            switches: Vec::new(),
        };
        let mut it = argv.iter();
        while let Some(arg) = it.next() {
            if let Some(name) = arg.strip_prefix("--") {
                if switches.contains(&name) {
                    a.switches.push(name.to_owned());
                } else if options.contains(&name) {
                    let value = it.next().ok_or_else(|| format!("--{name} needs a value"))?;
                    a.options.push((name.to_owned(), value.clone()));
                } else {
                    return Err(format!("unknown option --{name}"));
                }
            } else {
                a.positional.push(arg.clone());
            }
        }
        Ok(a)
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.options
            .iter()
            .rev()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    fn all(&self, name: &str) -> Vec<&str> {
        self.options
            .iter()
            .filter(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
            .collect()
    }

    fn has(&self, name: &str) -> bool {
        self.switches.iter().any(|s| s == name)
    }

    fn number(
        &self,
        name: &str,
        default: u64,
        range: std::ops::RangeInclusive<u64>,
    ) -> Result<u64, String> {
        match self.get(name) {
            None => Ok(default),
            Some(v) => v
                .parse::<u64>()
                .ok()
                .filter(|n| range.contains(n))
                .ok_or_else(|| {
                    format!(
                        "--{name} must be a whole number in {}..={}",
                        range.start(),
                        range.end()
                    )
                }),
        }
    }
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let result = match argv.first().map(String::as_str) {
        Some("run") => cmd_run(&argv[1..]),
        Some("revise") => revisions::command(&argv[1..]),
        Some("listen") => cmd_listen(&argv[1..]),
        Some("score") => cmd_score(&argv[1..]),
        Some("compare") => cmd_compare(&argv[1..]),
        Some("cases") => cmd_cases(&argv[1..]),
        Some("serve") => cmd_serve(&argv[1..]),
        None | Some("help" | "--help" | "-h") => {
            print!("{HELP}");
            Ok(())
        }
        Some(other) => Err(format!(
            "unknown command {other:?}; see overdaw-beat-eval help"
        )),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("overdaw-beat-eval: {err}");
            ExitCode::FAILURE
        }
    }
}

/// The model client named by `--agent` or `--agent-cmd`.
fn agent_option(a: &Args) -> Result<Agent, String> {
    let model = a.get("model").map(str::to_owned);
    Ok(match (a.get("agent"), a.get("agent-cmd")) {
        (Some(_), Some(_)) => return Err("use --agent or --agent-cmd, not both".into()),
        (_, Some(template)) => Agent::Command {
            template: template.to_owned(),
            model,
        },
        (None, None) => {
            return Err(
                "Choose a model client explicitly with --agent-cmd TEMPLATE or --agent claude"
                    .into(),
            );
        }
        (Some("claude"), None) => Agent::Claude {
            model,
            extra: a.all("agent-arg").into_iter().map(str::to_owned).collect(),
        },
        (Some(other), None) => {
            return Err(format!(
                "unknown agent {other:?}: use --agent claude or --agent-cmd TEMPLATE"
            ));
        }
    })
}

fn label_option(a: &Args) -> Result<String, String> {
    Ok(match a.get("label") {
        Some(l)
            if !l.is_empty()
                && l.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
                && l != "."
                && l != ".." =>
        {
            l.to_owned()
        }
        Some(l) => {
            return Err(format!(
                "--label {l:?} must be letters, digits, '-', '_' or '.'"
            ));
        }
        None => format!(
            "run-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs())
        ),
    })
}

fn cmd_run(argv: &[String]) -> Result<(), String> {
    let a = Args::parse(
        argv,
        &[
            "agent",
            "agent-cmd",
            "model",
            "agent-arg",
            "cases",
            "case",
            "runs",
            "timeout",
            "out",
            "label",
            "samples",
        ],
        &["no-audio"],
    )?;
    if let Some(extra) = a.positional.first() {
        return Err(format!("unexpected argument {extra:?}"));
    }
    let agent = agent_option(&a)?;
    let label = label_option(&a)?;
    let opts = RunOptions {
        cases: CaseFile::load(a.get("cases").map(Path::new))?,
        only: a.all("case").into_iter().map(str::to_owned).collect(),
        runs: a.number("runs", 1, 1..=100)? as u32,
        agent,
        timeout: Duration::from_secs(a.number("timeout", 900, 1..=86_400)?),
        out: PathBuf::from(a.get("out").unwrap_or("beat-eval")),
        label,
        samples: sample_dirs(&a)?,
        audio: !a.has("no-audio"),
        server_exe: std::env::current_exe()
            .map_err(|e| format!("could not find this program: {e}"))?,
    };
    let summary = run::run(&opts)?;
    print!("{}", run::markdown(&summary));
    eprintln!("\nResults: {}", opts.out.join(&opts.label).display());
    Ok(())
}

/// Ask a model about generated songs, with and without pictures.
fn cmd_listen(argv: &[String]) -> Result<(), String> {
    let a = Args::parse(
        argv,
        &[
            "agent",
            "agent-cmd",
            "model",
            "agent-arg",
            "case",
            "runs",
            "seed",
            "pictures",
            "timeout",
            "out",
            "label",
        ],
        &[],
    )?;
    if let Some(extra) = a.positional.first() {
        return Err(format!("unexpected argument {extra:?}"));
    }
    let opts = listen::Options {
        only: a.all("case").into_iter().map(str::to_owned).collect(),
        runs: a.number("runs", 1, 1..=100)? as u32,
        seed: a.number("seed", 1, 0..=1_000_000)?,
        pictures: match a.get("pictures").unwrap_or("both") {
            "both" => vec![true, false],
            "on" => vec![true],
            "off" => vec![false],
            other => return Err(format!("--pictures takes both, on or off, not {other:?}")),
        },
        agent: agent_option(&a)?,
        timeout: Duration::from_secs(a.number("timeout", 600, 1..=86_400)?),
        out: PathBuf::from(a.get("out").unwrap_or("listen-eval")),
        label: label_option(&a)?,
        server_exe: std::env::current_exe()
            .map_err(|e| format!("could not find this program: {e}"))?,
    };
    let summary = listen::run(&opts)?;
    print!("{}", listen::markdown(&summary));
    eprintln!("\nResults: {}", opts.out.join(&opts.label).display());
    Ok(())
}

fn sample_dirs(a: &Args) -> Result<Vec<PathBuf>, String> {
    a.all("samples")
        .into_iter()
        .map(|s| {
            let p = PathBuf::from(s);
            if !p.is_dir() {
                return Err(format!("--samples {s:?} is not a folder"));
            }
            p.canonicalize()
                .map_err(|e| format!("could not resolve {s:?}: {e}"))
        })
        .collect()
}

fn cmd_score(argv: &[String]) -> Result<(), String> {
    let a = Args::parse(
        argv,
        &["case", "cases", "brief", "session", "summary"],
        &["no-audio"],
    )?;
    let [project] = a.positional.as_slice() else {
        return Err("score needs exactly one project file".into());
    };
    let brief = match (a.get("case"), a.get("brief")) {
        (Some(_), Some(_)) => return Err("use --case or --brief, not both".into()),
        (Some(id), None) => CaseFile::load(a.get("cases").map(Path::new))?
            .case(id)?
            .brief
            .clone(),
        (None, Some(json)) => {
            let b: Brief = serde_json::from_str(json).map_err(|e| format!("bad --brief: {e}"))?;
            b.validate()?;
            b
        }
        (None, None) => Brief::default(),
    };
    let project = Path::new(project);
    if !project.is_file() {
        return Err(format!("{} is not a file", project.display()));
    }
    let bounce = std::env::temp_dir().join(format!("overdaw-beat-eval-{}.wav", std::process::id()));
    let summary = match a.get("summary") {
        Some(path) => Some(
            std::fs::read_to_string(path)
                .map_err(|e| format!("could not read --summary {path}: {e}"))?,
        ),
        None => None,
    };
    let card = run::score_files(
        project,
        &brief,
        a.get("session").map(Path::new),
        (!a.has("no-audio")).then_some(bounce.as_path()),
        summary.as_deref(),
    );
    let _ = std::fs::remove_file(&bounce);
    println!(
        "{}",
        serde_json::to_string_pretty(&card).unwrap_or_default()
    );
    Ok(())
}

fn cmd_compare(argv: &[String]) -> Result<(), String> {
    let a = Args::parse(argv, &[], &[])?;
    let [before, after] = a.positional.as_slice() else {
        return Err("compare needs two evals: compare BEFORE AFTER".into());
    };
    let before = run::load_summary(Path::new(before))?;
    let after = run::load_summary(Path::new(after))?;
    print!("{}", compare::compare(&before, &after));
    Ok(())
}

fn cmd_cases(argv: &[String]) -> Result<(), String> {
    let a = Args::parse(argv, &["cases"], &[])?;
    let file = CaseFile::load(a.get("cases").map(Path::new))?;
    for c in &file.cases {
        println!("{:<14} {}", c.id, c.prompt);
    }
    Ok(())
}

fn paths_overlap(a: &Path, b: &Path) -> bool {
    let ca = daw_save::save::canonical_project_path(a);
    let cb = daw_save::save::canonical_project_path(b);
    if ca == cb {
        return true;
    }
    daw_core::file_io::paths_refer_to_same_file(a, b).unwrap_or(false)
}

fn cmd_serve(argv: &[String]) -> Result<(), String> {
    let a = Args::parse(
        argv,
        &["project", "start", "samples", "log", "session"],
        &["share-images", "revision-trial"],
    )?;
    let path = PathBuf::from(a.get("project").ok_or("serve needs --project FILE")?);
    let log_path = a.get("log").map(PathBuf::from);
    let session_path = a.get("session").map(PathBuf::from);
    // A saved --start song is an input too: creating its variation must
    // never truncate the original as a tool log or replace it with stats.
    let start = a.get("start");
    let source = start
        .filter(|s| !matches!(*s, "empty" | "demo"))
        .map(Path::new);
    for (flag, out) in [("--log", &log_path), ("--session", &session_path)] {
        let Some(out) = out else { continue };
        for (input_flag, input) in [("--project", Some(path.as_path())), ("--start", source)] {
            if let Some(input) = input
                && paths_overlap(input, out)
            {
                return Err(format!(
                    "{flag} ({}) must not point to the same file as {input_flag} ({})",
                    out.display(),
                    input.display()
                ));
            }
        }
    }
    if let (Some(log), Some(session)) = (&log_path, &session_path)
        && paths_overlap(log, session)
    {
        return Err("--log and --session must be separate files".into());
    }
    let samples = sample_dirs(&a)?;
    let canonical = daw_save::save::canonical_project_path(&path);
    let mut lock_name = canonical.as_os_str().to_owned();
    lock_name.push(".serve.lock");
    let lock_path = PathBuf::from(lock_name);
    if std::fs::symlink_metadata(&lock_path).is_ok_and(|meta| !meta.is_file()) {
        return Err("Session lock path is not a regular file".into());
    }
    let writer = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| format!("Cannot open session lock: {e}"))?;
    writer
        .try_lock()
        .map_err(|e| format!("Another session may be editing this project: {e}"))?;
    struct ServeLockGuard(std::fs::File);
    impl Drop for ServeLockGuard {
        fn drop(&mut self) {
            let _ = self.0.unlock();
        }
    }
    let _serve_guard = ServeLockGuard(writer);
    // Take the same lock as native desktop saves before opening the song
    // and keep it until HeadlessHost records the file it actually loaded.
    // Otherwise a desktop publication between load and fingerprint can be
    // mistaken for the starting edit's baseline.
    let initial_write_guard = daw_save::save::lock_project_write(&canonical)
        .map_err(|e| format!("Cannot lock project for opening: {e}"))?;
    let project = open_session(&canonical, start)?;
    // Bounces stay in the run folder beside the project, whatever path the
    // model asks for.
    let bounce_dir = match canonical.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let mut host = HeadlessHost::new(project, Some(canonical), samples)
        .with_bounce_dir(bounce_dir)
        .with_image_sharing(a.has("share-images"));
    drop(initial_write_guard);
    let outputs = serve::Outputs {
        log: log_path,
        session: session_path,
    };
    let stdin = std::io::stdin();
    if a.has("revision-trial") {
        let trial = revisions::Trial::new(host.project());
        serve::serve_trial(
            &mut host,
            stdin.lock(),
            std::io::stdout().lock(),
            &outputs,
            Some(trial),
        )
    } else {
        serve::serve(&mut host, stdin.lock(), std::io::stdout().lock(), &outputs)
    }
    .map_err(|e| format!("stdio failed: {e}"))?;
    Ok(())
}

/// The project a `serve` session works on, already on disk at `path`.
///
/// The session saves over `path` after every edit, so a song that was there
/// first is only ever continued, never replaced by a different start.
fn open_session(path: &Path, start: Option<&str>) -> Result<Project, String> {
    let load = |file: &Path, what: &str| {
        Project::load_from_file(file)
            .map_err(|e| format!("could not load {what} {}: {e}", file.display()))
    };
    // A dangling link counts as taken too: saving would write through it.
    if path.symlink_metadata().is_ok() {
        let same = |file: &str| {
            daw_core::file_io::paths_refer_to_same_file(path, Path::new(file)).unwrap_or(false)
        };
        return match start {
            None => load(path, "--project"),
            Some(file) if !matches!(file, "empty" | "demo") && same(file) => {
                load(path, "--project")
            }
            Some(other) => Err(format!(
                "{} already holds a song, and --start {other} would replace it. Leave out --start to continue that song, or choose a new --project file",
                path.display()
            )),
        };
    }
    // A new song must not take over an orphaned Creative Journal. The CLI
    // holds the destination project-write lock through creation, so a
    // cooperating journal edit cannot appear between this check and save.
    daw_mcp::journal::refuse_occupied(path)?;
    let (memory_project, disk_project) = match start.unwrap_or("empty") {
        "empty" => {
            let p = HeadlessHost::empty_project();
            (p.clone(), p)
        }
        "demo" => {
            let p = Project::demo_4bar();
            (p.clone(), p)
        }
        file => {
            // Save As keeps media attached to the source project, not to an
            // accidentally same-named file beside the new song. Use the same
            // path handling as a desktop copy; no external media is moved.
            let source = Path::new(file);
            let mut copied = load(source, "--start")?;
            // Like private-by-default desktop Save As, a newly enabled
            // variant has an independent empty journal, not the source's
            // identity. Continuing an existing song returned above instead.
            if copied.journal_id.is_some() {
                copied.journal_id =
                    Some(daw_mcp::generate_session_token().map_err(|e| e.to_string())?);
            }
            daw_save::resolve_paths(&mut copied, source);
            let destination = std::path::absolute(path)
                .map_err(|e| format!("could not resolve destination {}: {e}", path.display()))?;
            let saved = daw_save::paths::prepare_for_save(&copied, &destination);
            (copied, saved)
        }
    };
    // Claim the name without replacing: a file that appeared since the check
    // above is somebody's song too.
    disk_project
        .save_to_file_with_overwrite(path, false)
        .map_err(|e| format!("could not create {}: {e}", path.display()))?;
    Ok(memory_project)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn options_switches_and_positionals_parse() {
        let a = Args::parse(
            &argv(&[
                "p.json",
                "--case",
                "a",
                "--case",
                "b",
                "--no-audio",
                "--runs",
                "3",
            ]),
            &["case", "runs"],
            &["no-audio"],
        )
        .unwrap();
        assert_eq!(a.positional, ["p.json"]);
        assert_eq!(a.all("case"), ["a", "b"]);
        assert_eq!(a.get("case"), Some("b"));
        assert!(a.has("no-audio"));
        assert_eq!(a.number("runs", 1, 1..=100), Ok(3));
        assert!(a.number("missing", 7, 1..=9) == Ok(7));
        assert!(Args::parse(&argv(&["--bogus"]), &[], &[]).is_err());
        assert!(Args::parse(&argv(&["--case"]), &["case"], &[]).is_err());
        let zero = Args::parse(&argv(&["--runs", "0"]), &["runs"], &[]).unwrap();
        assert!(zero.number("runs", 1, 1..=100).is_err());
    }

    #[test]
    fn serve_copies_relative_media_from_source_folder_not_destination_decoy() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        let target = temp.path().join("target");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(source.join("same.wav"), b"source-song").unwrap();
        std::fs::write(target.join("same.wav"), b"decoy").unwrap();
        let src = source.join("original.overdaw.json");
        let dst = target.join("variant.overdaw.json");
        let mut p = HeadlessHost::empty_project();
        let tid = p.tracks[0].id;
        p.add_audio_clip(tid, "Relative", "same.wav", 0, 960)
            .unwrap();
        p.save_to_file(&src).unwrap();
        let original = std::fs::read(&src).unwrap();
        let copied = open_session(&dst, Some(src.to_str().unwrap())).unwrap();
        assert_eq!(
            copied.tracks[0].audio_clips[0].file_path,
            source.join("same.wav").to_str().unwrap()
        );
        let loaded = Project::load_from_file(&dst).unwrap();
        assert_eq!(
            loaded.tracks[0].audio_clips[0].file_path,
            source.join("same.wav").to_str().unwrap()
        );
        assert_eq!(std::fs::read(src).unwrap(), original);
        assert_eq!(std::fs::read(target.join("same.wav")).unwrap(), b"decoy");
        // In memory the copy keeps its resolved path; on disk a same-directory copy stays portable.
        let same_folder = source.join("same-folder.overdaw.json");
        let copied = open_session(
            &same_folder,
            Some(source.join("original.overdaw.json").to_str().unwrap()),
        )
        .unwrap();
        assert_eq!(
            copied.tracks[0].audio_clips[0].file_path,
            source.join("same.wav").to_str().unwrap()
        );
        let reloaded = Project::load_from_file(&same_folder).unwrap();
        assert_eq!(reloaded.tracks[0].audio_clips[0].file_path, "same.wav");
    }

    #[test]
    fn serve_copy_gets_independent_empty_journal_and_continuation_keeps_it() {
        use daw_mcp::journal::{self, Change};
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("Source.overdaw.json");
        let dst = dir.path().join("Copy.overdaw.json");
        let source_id = "0123456789abcdef0123456789abcdef";
        let mut p = HeadlessHost::empty_project();
        p.journal_id = Some(source_id.into());
        p.save_to_file(&src).unwrap();
        let empty = journal::read(&src, source_id).unwrap();
        let original =
            journal::update(&src, &empty, Change::Add("intent", "Original answer"), true).unwrap();
        let original_song = std::fs::read(&src).unwrap();
        let copy = open_session(&dst, Some(src.to_str().unwrap())).unwrap();
        let id = copy
            .journal_id
            .as_deref()
            .expect("copy keeps journal enabled");
        assert_ne!(id, source_id);
        assert_eq!(
            Project::load_from_file(&dst).unwrap().journal_id.as_deref(),
            Some(id)
        );
        let empty = journal::read(&dst, id).unwrap();
        assert_eq!(empty.revision, 0);
        assert!(empty.entries.is_empty());
        let edited = journal::update(
            &dst,
            &empty,
            Change::Add("question", "Only in the copy"),
            false,
        )
        .unwrap();
        assert_eq!(
            open_session(&dst, None).unwrap().journal_id.as_deref(),
            Some(id)
        );
        assert_eq!(journal::read(&dst, id).unwrap(), edited);
        assert_eq!(journal::read(&src, source_id).unwrap(), original);
        assert_eq!(std::fs::read(&src).unwrap(), original_song);
    }

    #[test]
    fn serve_refuses_a_new_song_at_an_orphaned_journal_without_touching_it() {
        use daw_mcp::journal::{self, Change};
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("Source.overdaw.json");
        let dst = dir.path().join("Abandoned.overdaw.json");
        let id = "0123456789abcdef0123456789abcdef";
        let mut p = HeadlessHost::empty_project();
        p.journal_id = Some(id.into());
        p.save_to_file(&src).unwrap();
        p.save_to_file(&dst).unwrap();
        let empty = journal::read(&dst, id).unwrap();
        journal::update(
            &dst,
            &empty,
            Change::Add("locked_part", "Old arrangement"),
            false,
        )
        .unwrap();
        std::fs::remove_file(&dst).unwrap();
        let before = std::fs::read(journal::sidecar(&dst)).unwrap();
        let original = std::fs::read(&src).unwrap();
        assert!(open_session(&dst, Some(src.to_str().unwrap())).is_err());
        assert!(!dst.exists());
        assert!(open_session(&dst, None).is_err());
        assert!(!dst.exists());
        assert_eq!(std::fs::read(journal::sidecar(&dst)).unwrap(), before);
        assert_eq!(std::fs::read(&src).unwrap(), original);
    }

    #[test]
    fn serve_continues_an_existing_song_and_never_replaces_it() {
        let dir = tempfile::tempdir().unwrap();
        let song = dir.path().join("song.overdaw.json");
        let mut kept = HeadlessHost::empty_project();
        kept.name = "Keep me".into();
        kept.save_to_file(&song).unwrap();
        let bytes = std::fs::read(&song).unwrap();

        assert_eq!(open_session(&song, None).unwrap().name, "Keep me");
        let own = song.display().to_string();
        assert_eq!(open_session(&song, Some(&own)).unwrap().name, "Keep me");
        let other = dir.path().join("other.overdaw.json");
        HeadlessHost::empty_project().save_to_file(&other).unwrap();
        for start in ["empty", "demo", other.to_str().unwrap()] {
            let err = open_session(&song, Some(start)).unwrap_err();
            assert!(err.contains("already holds a song"), "{start}: {err}");
        }
        assert_eq!(std::fs::read(&song).unwrap(), bytes);

        // Something that is not a song is left alone as well.
        let notes = dir.path().join("notes.txt");
        std::fs::write(&notes, "keep these notes").unwrap();
        assert!(open_session(&notes, None).is_err());
        assert_eq!(std::fs::read(&notes).unwrap(), b"keep these notes");

        // A new name starts as asked and is on disk at once.
        let new = dir.path().join("new.overdaw.json");
        let demo = open_session(&new, Some("demo")).unwrap();
        assert_eq!(demo.tracks, Project::demo_4bar().tracks);
        assert!(!demo.tracks[0].clips.is_empty());
        assert!(new.is_file());
    }
}
