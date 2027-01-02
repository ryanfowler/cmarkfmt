//! The `cmarkfmt` command.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, ValueEnum};
use cmarkfmt::{Bullet, Emphasis, Formatter, LineEnding, Syntax, Wrap};

/// Format Markdown files.
///
/// The command writes the result to standard output, unless you use --write or
/// --check.
///
/// Exit status: 0 for success, 1 if --check finds a file that is not
/// formatted, 2 for an error.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// The files to format. Without files, or for "-", read standard input.
    files: Vec<PathBuf>,

    /// Replace the content of each file.
    #[arg(short, long, conflicts_with = "check")]
    write: bool,

    /// List the files that are not formatted. Do not change them.
    #[arg(short, long)]
    check: bool,

    /// Make sure that the output has the same meaning as the input. If not,
    /// report an error and do not write the output. This is slower.
    #[arg(long)]
    verify: bool,

    /// Line breaks in paragraphs: "preserve", "never", or a number of columns.
    /// With no value, wraps at 80 columns.
    #[arg(
        long,
        default_value = "preserve",
        default_missing_value = "80",
        num_args = 0..=1,
        require_equals = true,
        value_parser = parse_wrap
    )]
    wrap: Wrap,

    /// The Markdown syntax of the input.
    #[arg(long, value_enum, default_value_t)]
    syntax: SyntaxArg,

    /// The preferred marker for bullet lists.
    #[arg(long, value_enum, default_value_t)]
    bullet: BulletArg,

    /// The preferred marker for emphasis.
    #[arg(long, value_enum, default_value_t)]
    emphasis: EmphasisArg,

    /// The line ending of the output.
    #[arg(long, value_enum, default_value_t)]
    line_ending: LineEndingArg,
}

#[derive(Clone, Copy, Default, ValueEnum)]
enum SyntaxArg {
    Commonmark,
    #[default]
    Gfm,
    Extended,
}

#[derive(Clone, Copy, Default, ValueEnum)]
enum BulletArg {
    #[default]
    Dash,
    Asterisk,
    Plus,
}

#[derive(Clone, Copy, Default, ValueEnum)]
enum EmphasisArg {
    Asterisk,
    #[default]
    Underscore,
}

#[derive(Clone, Copy, Default, ValueEnum)]
enum LineEndingArg {
    #[default]
    Lf,
    Crlf,
    Auto,
}

fn parse_wrap(value: &str) -> Result<Wrap, String> {
    match value {
        "preserve" => Ok(Wrap::Preserve),
        "never" => Ok(Wrap::Never),
        _ => match value.parse() {
            Ok(width) if width > 0 => Ok(Wrap::Width(width)),
            _ => Err("expected \"preserve\", \"never\", or a positive number".to_owned()),
        },
    }
}

impl Cli {
    fn formatter(&self) -> Formatter {
        Formatter::new()
            .wrap(self.wrap)
            .verify(self.verify)
            .syntax(match self.syntax {
                SyntaxArg::Commonmark => Syntax::CommonMark,
                SyntaxArg::Gfm => Syntax::Gfm,
                SyntaxArg::Extended => Syntax::Extended,
            })
            .bullet(match self.bullet {
                BulletArg::Dash => Bullet::Dash,
                BulletArg::Asterisk => Bullet::Asterisk,
                BulletArg::Plus => Bullet::Plus,
            })
            .emphasis(match self.emphasis {
                EmphasisArg::Asterisk => Emphasis::Asterisk,
                EmphasisArg::Underscore => Emphasis::Underscore,
            })
            .line_ending(match self.line_ending {
                LineEndingArg::Lf => LineEnding::Lf,
                LineEndingArg::Crlf => LineEnding::CrLf,
                LineEndingArg::Auto => LineEnding::Auto,
            })
    }

    /// Processes one file. Returns false if `--check` finds a difference.
    fn process(&self, formatter: &Formatter, path: &Path) -> io::Result<bool> {
        let is_stdin = path == Path::new("-");
        let input = if is_stdin {
            let mut input = String::new();
            io::stdin().lock().read_to_string(&mut input)?;
            input
        } else {
            fs::read_to_string(path)?
        };
        let output = formatter.format(&input).map_err(io::Error::other)?;

        if self.check {
            if input != output {
                writeln!(io::stdout(), "{}", path.display())?;
            }
            return Ok(input == output);
        }
        if !self.write || is_stdin {
            let mut stdout = io::stdout().lock();
            stdout.write_all(output.as_bytes())?;
            stdout.flush()?;
        } else if input != output {
            replace_file(path, &output)?;
        }
        Ok(true)
    }
}

/// Replaces the content of a file in one operation. If there is an error, the
/// file keeps its content.
fn replace_file(path: &Path, content: &str) -> io::Result<()> {
    // Without this, the new file would replace a symbolic link.
    let path = path.canonicalize()?;
    let directory = path.parent().unwrap_or(Path::new("."));
    let metadata = fs::metadata(&path)?;
    if metadata.permissions().readonly() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the file is read-only",
        ));
    }
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(content.as_bytes())?;
    file.as_file().set_permissions(metadata.permissions())?;
    file.as_file().sync_all()?;
    file.persist(&path)?;
    Ok(())
}

fn main() -> ExitCode {
    let mut cli = Cli::parse();
    if cli.files.is_empty() {
        cli.files.push(PathBuf::from("-"));
    }
    let formatter = cli.formatter();
    let (mut has_error, mut is_formatted) = (false, true);
    for path in &cli.files {
        match cli.process(&formatter, path) {
            Ok(result) => is_formatted &= result,
            // The reader does not need more output, for example `head`.
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => break,
            Err(error) => {
                has_error = true;
                eprintln!("cmarkfmt: {}: {error}", path.display());
            }
        }
    }
    match (has_error, is_formatted) {
        (true, _) => ExitCode::from(2),
        (false, false) => ExitCode::from(1),
        (false, true) => ExitCode::SUCCESS,
    }
}
