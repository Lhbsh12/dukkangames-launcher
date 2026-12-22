//! `DukkanGamesMods`: standalone CLI for the `mods\` folder beside the engine.

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "\
DukkanGamesMods [--dir <mods folder>] <command>

  list                       show mods and their load order
  enable <name>              move a user mod back from disabled\\
  disable <name>             move a user mod to disabled\\
  add <file> [--overwrite]   copy a .dll or .asi into the mods folder
  remove <name>              move a user mod to removed\\
  order <name> <position>    set when an enabled user mod loads (1 = first)
  off                        turn all third-party user mods off (keeps Arabic)
  on                         turn user mods back on

The default folder is 'mods' beside DukkanGamesMods.exe. Changes apply the next
time the game starts.";

const WARNING: &str = "Mods are native code with full access to your PC. \
Only install mods from sources you trust.";

enum Failure {
    Usage(String),
    Io(io::Error),
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Failure::Io(error)
    }
}

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let default_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.join("mods")));
    match run(
        args,
        default_dir,
        larp_modman::env_off(),
        &mut io::stdout().lock(),
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure::Usage(message)) => {
            eprintln!("{message}\n\n{USAGE}");
            ExitCode::from(2)
        }
        Err(Failure::Io(error)) => {
            eprintln!("Error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(
    mut args: Vec<OsString>,
    default_dir: Option<PathBuf>,
    env_off: bool,
    out: &mut dyn Write,
) -> Result<(), Failure> {
    let usage = |message: &str| Failure::Usage(message.into());
    let mut dir = None;

    if let Some(at) = args.iter().position(|a| a == "--dir") {
        if at + 1 >= args.len() {
            return Err(usage("--dir needs a folder"));
        }
        dir = Some(PathBuf::from(args.remove(at + 1)));
        args.remove(at);
    }
    let overwrite = args.iter().any(|a| a == "--overwrite");
    args.retain(|a| a != "--overwrite");

    let Some(command) = args.first().and_then(|a| a.to_str()) else {
        return Err(usage("no command"));
    };
    if matches!(command, "help" | "--help" | "-h") {
        writeln!(out, "{USAGE}")?;
        return Ok(());
    }
    let dir = dir
        .or(default_dir)
        .ok_or_else(|| usage("give the mods folder with --dir"))?;
    let rest = &args[1..];
    let text = |a: &OsString| a.to_string_lossy().into_owned();
    if overwrite && command != "add" {
        return Err(usage("--overwrite only goes with add"));
    }

    match (command, rest) {
        ("list", []) => print_list(&dir, env_off, out)?,
        ("enable" | "disable", [name]) => {
            larp_modman::set_enabled(&dir, &text(name), command == "enable")?;
            writeln!(out, "{} is {command}d.", text(name))?;
        }
        ("add", [file]) => match larp_modman::add(&dir, Path::new(file), overwrite) {
            Ok(path) => writeln!(out, "Added {}.\n{WARNING}", path.display())?,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                return Err(io::Error::new(
                    error.kind(),
                    format!("{error}. Add --overwrite to replace it."),
                )
                .into());
            }
            Err(error) => return Err(error.into()),
        },
        ("remove", [name]) => {
            larp_modman::remove(&dir, &text(name))?;
            writeln!(out, "Moved {} to {}.", text(name), larp_modman::REMOVED_DIR)?;
        }
        ("order", [name, position]) => {
            let position = text(position)
                .parse()
                .map_err(|_| usage("the position is a number, 1 for first"))?;
            larp_modman::set_order(&dir, &text(name), position)?;
            print_list(&dir, env_off, out)?;
        }
        ("off", []) => {
            larp_modman::set_all_off(&dir, true)?;
            writeln!(out, "All user mods are off (Arabic localization stays active).")?;
        }
        ("on", []) => {
            larp_modman::set_all_off(&dir, false)?;
            writeln!(out, "User mods are on.")?;
            if env_off {
                writeln!(
                    out,
                    "LARP_NO_MODS=1 is still set here, which turns all mods off."
                )?;
            }
        }
        _ => return Err(usage("unknown command, or wrong number of arguments")),
    }
    Ok(())
}

fn print_list(dir: &Path, env_off: bool, out: &mut dyn Write) -> io::Result<()> {
    let mods = larp_modman::list(dir)?;
    writeln!(out, "Mods folder: {}", dir.display())?;
    if larp_modman::is_all_off(dir) {
        writeln!(out, "All user mods are OFF ({}).", larp_modman::OFF_MARKER)?;
    }
    if env_off {
        writeln!(out, "All mods are OFF here (LARP_NO_MODS=1).")?;
    }
    if mods.is_empty() {
        return writeln!(out, "No mods.");
    }
    writeln!(
        out,
        "{:>3}  {:<10}  {:<4}  {:>10}  name",
        "#", "state", "kind", "bytes"
    )?;
    for m in mods {
        let position = match (m.managed_by, m.position) {
            (Some(larp_modman::ManagedOwner::ArabicLocalization), _) => "ar".to_owned(),
            (None, Some(p)) => p.to_string(),
            (None, None) => "-".to_owned(),
        };
        let state = if m.managed_by.is_some() {
            "arabic"
        } else if m.enabled {
            "enabled"
        } else {
            "disabled"
        };
        writeln!(
            out,
            "{position:>3}  {state:<10}  {:<4}  {:>10}  {}",
            m.kind.as_str(),
            m.size,
            m.name
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Failure, run};
    use std::ffi::OsString;
    use std::fs;
    use std::path::Path;

    fn cli(dir: &Path, args: &[&str]) -> (u8, String) {
        let mut all: Vec<OsString> = vec!["--dir".into(), dir.into()];
        all.extend(args.iter().map(OsString::from));
        let mut out = Vec::new();
        let (code, error) = match run(all, None, false, &mut out) {
            Ok(()) => (0, String::new()),
            Err(Failure::Usage(message)) => (2, message),
            Err(Failure::Io(error)) => (1, error.to_string()),
        };
        (code, String::from_utf8(out).unwrap() + &error)
    }

    #[test]
    fn drives_every_command_and_refuses_arabic_mutations() {
        let root = std::env::temp_dir().join(format!("dukkan-mods-cli-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (dir, source) = (root.join("mods"), root.join("menu.dll"));
        fs::create_dir_all(&root).unwrap();
        fs::write(&source, "x").unwrap();
        let source = source.to_str().unwrap();

        assert!(cli(&dir, &["list"]).1.contains("No mods."));
        assert!(!dir.exists());
        assert_eq!(cli(&dir, &["add", source]).0, 0);
        let again = cli(&dir, &["add", source]);
        assert!(again.0 == 1 && again.1.contains("--overwrite"));
        assert_eq!(cli(&dir, &["add", source, "--overwrite"]).0, 0);
        assert_eq!(cli(&dir, &["disable", "menu.dll"]).0, 0);
        assert!(cli(&dir, &["list"]).1.contains("disabled"));
        assert_eq!(cli(&dir, &["enable", "menu.dll"]).0, 0);
        assert!(cli(&dir, &["order", "menu.dll", "1"]).1.contains("enabled"));
        assert_eq!(cli(&dir, &["off"]).0, 0);
        assert!(cli(&dir, &["list"]).1.contains("All user mods are OFF"));
        assert_eq!(cli(&dir, &["on"]).0, 0);

        fs::write(dir.join("gta6_arabic_fr.dll"), "ar").unwrap();
        let listed = cli(&dir, &["list"]);
        assert_eq!(listed.0, 0);
        assert!(listed.1.contains("arabic") && listed.1.contains("gta6_arabic_fr.dll"));
        assert_eq!(cli(&dir, &["disable", "gta6_arabic_fr.dll"]).0, 1);
        assert_eq!(cli(&dir, &["remove", "gta6_arabic_fr.dll"]).0, 1);

        assert_eq!(cli(&dir, &["remove", "menu.dll"]).0, 0);
        assert_eq!(cli(&dir, &["remove", "menu.dll"]).0, 1);
        for wrong in [
            &["order", "menu.dll", "x"][..],
            &["list", "extra"],
            &["frob"],
            &[],
        ] {
            assert_eq!(cli(&dir, wrong).0, 2, "{wrong:?}");
        }
        assert_eq!(cli(&dir, &["remove", "a.dll", "--overwrite"]).0, 2);
        fs::remove_dir_all(&root).unwrap();
    }
}
