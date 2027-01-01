//! Command-line interface for compiling one TeX-like file to XDV/PDF.

use std::env;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use clap::Parser;
use mimalloc::MiMalloc;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

#[derive(Parser)]
#[command(
    name = "rutex",
    version,
    about = "Typeset an ASCII document in the supported TeX subset.",
    after_help = AFTER_HELP
)]
struct Cli {
    /// Input TeX file
    #[arg(value_name = "INPUT_TEX")]
    input: PathBuf,

    /// Write the final file to this path (default: input name with .pdf or .xdv)
    #[arg(short, long, value_name = "PATH")]
    output: Option<PathBuf>,

    /// Write XDV directly instead of invoking xdvipdfmx
    #[arg(long)]
    xdv: bool,

    /// Path to the xdvipdfmx executable (default: RUTEX_XDVIPDFMX or xdvipdfmx)
    #[arg(long, value_name = "PATH")]
    driver: Option<PathBuf>,

    /// Add a directory containing TFM/PFB files (repeatable)
    #[arg(long = "font-dir", value_name = "DIR")]
    font_dirs: Vec<PathBuf>,
}

const AFTER_HELP: &str = r#"Supported commands: \def, \gdef, \edef, \xdef, \long, \outer, \protected,
                    \let, \global, \expandafter,
                    \expanded, \noexpand, \unexpanded, \futurelet, \uppercase, \lowercase,
                    \csname, \endcsname, \string, \meaning,
                    \detokenize, \number, \romannumeral, \iftrue, \iffalse,
                    \ifdefined, \ifcsname, \ifx, \if, \ifcat, \ifnum, \ifdim,
                    \ifodd, \ifcase, \ifhmode, \ifvmode, \ifmmode, \ifinner,
                    \unless, \else, \or, \fi, \font, \par, \newline, \-, \/,
                    \hyphenation, \setlanguage, \relax, \bye, \end
Register commands: \count, \dimen, \skip, \toks, \countdef, \dimendef,
                   \skipdef, \toksdef, \advance, \multiply, \divide,
                   \afterassignment, \aftergroup, \the, \showthe,
                   \globaldefs, \mag, \catcode, \sfcode, \uccode, \lccode,
                   \delcode, \escapechar, \endlinechar, \newlinechar
Format loading: \input, \endinput, \jobname, \openin, \read, \closein, \openout, \closeout,
                \immediate, \write, \special, \show, \message, \errmessage, \patterns,
                \chardef,
                \uccode, \lccode, \sfcode, \delcode, \output, \setbox,
                \hbox, \vbox, \vtop, \vcenter, \vrule, \hrule, \showlists, \showbox,
                \wd, \ht, \dp
Output boxes: \shipout, \box, \copy, \unvbox, \unhbox, \unvcopy, \unhcopy,
              \lastbox, \vsplit, \vadjust, \insert
Spacing/nodes: \hskip, \vskip, \kern, \hfil, \hfill, \hfilneg, \hss,
               \vfil, \vfill, \vfilneg, \vss, \penalty, \raise, \lower,
               \moveleft, \moveright, \leaders, \cleaders, \xleaders,
               \lastskip, \lastkern, \lastpenalty, \lastnodetype,
               \unskip, \unkern, \unpenalty
Layout assignments: \hsize, \parindent, \baselineskip, \parskip, \vsize,
                    \topskip, \lineskip, \lineskiplimit,
                    \leftskip, \rightskip, \parfillskip, \spaceskip, \xspaceskip,
                    \hangindent, \hangafter, \parshape,
                    \maxdepth, \hoffset, \voffset,
                    \scriptspace, \nulldelimiterspace, \delimitershortfall, \delimiterfactor,
                    \lefthyphenmin, \righthyphenmin, \language, \looseness
Line breaking: \pretolerance, \tolerance, \emergencystretch,
               \linepenalty, \hyphenpenalty, \exhyphenpenalty,
               \adjdemerits, \doublehyphendemerits, \finalhyphendemerits
Page state: \prevgraf, \badness, \prevdepth, \pagegoal, \pagetotal, \pagedepth,
            \pageshrink, \pagestretch, \pagefilstretch, \pagefillstretch, \pagefilllstretch,
            \mark, \topmark, \firstmark, \botmark
Fonts: declare and select explicitly with \font\name=family [at size | scaled factor];
       \char, \accent, \fontname, \nullfont, \hyphenchar, \fontdimen,
       \rm, \bf, and \it are document or format macros, not core built-ins
The engine starts in TeX82 INITEX state: formats or documents define catcodes, parameters, fonts, math symbols, \sqrt, accents, and \rm/\bf/\it.
Math: $...$ and $$...$$ (mathchar/mathchardef, mathchoice, scripts, limits, fractions, marks, groups)
Math radicals: \radical (growing signs and extensible pieces); formats may define \sqrt over it
Math accents: \mathaccent; formats may define \hat, \tilde, \bar, \vec, \dot, \ddot, \widehat, \widetilde
Display math: $$...$$ centered block, \eqno, \leqno, short/long display glue
Display layout: \displaywidth, \displayindent, \abovedisplayskip, \abovedisplayshortskip,
                \belowdisplayskip, \belowdisplayshortskip, \predisplaypenalty,
                \postdisplaypenalty, \displaywidowpenalty
Math setup: \mathcode, \fam, \textfont, \scriptfont, \scriptscriptfont, \skewchar, \mathop, \limits, \nolimits, \displaylimits
Math spacing: \thinmuskip, \medmuskip, \thickmuskip, \mskip, \mkern, \muskip, \nonscript
Delimiters: \left, \right, \middle, TFM next-larger and extensible recipe assembly
Escaped characters: \% \$ \& \# \_ \{ \}"#;

fn main() {
    let cli = Cli::parse();
    if let Err(error) = run(cli) {
        eprintln!("rutex: {error:#}");
        process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    let output = cli
        .output
        .unwrap_or_else(|| default_output(&cli.input, cli.xdv));
    let source = fs::read_to_string(&cli.input)
        .with_context(|| format!("cannot read {}", cli.input.display()))?;
    let options = rutex::RenderOptions {
        font_dirs: cli.font_dirs.clone(),
        use_texmf: true,
    };
    let jobname = cli.input.file_stem().and_then(|name| name.to_str());
    let document =
        rutex::typeset_in_dir_with_jobname(&source, cli.input.parent(), jobname, &options)
            .with_context(|| cli.input.display().to_string())?;
    let log_path = cli.input.with_extension("log");
    fs::write(&log_path, &document.log)
        .with_context(|| format!("cannot write {}", log_path.display()))?;
    if document.pages.is_empty() {
        if output != Path::new("-") {
            println!("no pages of output");
        }
        return Ok(());
    }
    let xdv = rutex::xdv::write_xdv(&document)
        .with_context(|| format!("cannot serialize XDV for {}", cli.input.display()))?;
    if cli.xdv {
        if output == Path::new("-") {
            std::io::stdout()
                .lock()
                .write_all(&xdv)
                .context("cannot write XDV to stdout")?;
        } else {
            fs::write(&output, xdv)
                .with_context(|| format!("cannot write {}", output.display()))?;
            println!("wrote {}", output.display());
        }
        return Ok(());
    }

    let driver = cli
        .driver
        .or_else(|| env::var_os("RUTEX_XDVIPDFMX").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("xdvipdfmx"));
    convert_to_pdf(&document, &xdv, &driver, &output, &cli.font_dirs)?;
    if output != Path::new("-") {
        println!("wrote {}", output.display());
    }
    Ok(())
}

fn default_output(input: &Path, xdv: bool) -> PathBuf {
    input.with_extension(if xdv { "xdv" } else { "pdf" })
}

fn convert_to_pdf(
    document: &rutex::Document,
    xdv: &[u8],
    driver: &Path,
    output: &Path,
    font_dirs: &[PathBuf],
) -> Result<()> {
    let xdv_file = TempFile::new("rutex-xdv", "xdv")?;
    fs::write(xdv_file.path(), xdv)
        .with_context(|| format!("cannot write {}", xdv_file.path().display()))?;

    let font_map = write_font_map(document)?;
    let tfm_path = font_search_path(document, font_dirs);
    let mut command = Command::new(driver);
    command.arg("-q");
    if let Some(map) = &font_map {
        command.arg("-f").arg(map.path());
    }
    let output_temp = if output == Path::new("-") {
        None
    } else {
        let directory = output
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        Some(TempFile::new_in(directory, "rutex-pdf", "pdf")?)
    };
    let driver_output = output_temp.as_ref().map_or(output, TempFile::path);
    command.arg("-o").arg(driver_output).arg(xdv_file.path());
    if output == Path::new("-") {
        command.stdout(Stdio::inherit());
    } else {
        command.stdout(Stdio::null());
    }
    command.stderr(Stdio::piped());
    if let Some(path) = tfm_path {
        command.env("TFMFONTS", &path);
        command.env("TEXFONTS", &path);
    }

    let result = command.output().with_context(|| {
        format!(
            "cannot execute xdvipdfmx driver {} (install TeX Live or pass --driver)",
            driver.display()
        )
    })?;
    if !result.status.success() {
        let stderr = String::from_utf8_lossy(&result.stderr);
        bail!(
            "xdvipdfmx failed with status {}{}",
            result.status,
            if stderr.trim().is_empty() {
                String::new()
            } else {
                format!(": {}", stderr.trim())
            }
        );
    }
    if let Some(temp) = output_temp {
        fs::rename(temp.path(), output)
            .with_context(|| format!("cannot move PDF into {}", output.display()))?;
    }
    Ok(())
}

fn write_font_map(document: &rutex::Document) -> Result<Option<TempFile>> {
    if document.fonts.is_empty() {
        return Ok(None);
    }
    let map = TempFile::new("rutex-fontmap", "map")?;
    let mut contents = String::new();
    for (_, face) in document.fonts.faces() {
        let path =
            fs::canonicalize(face.type1_path()).unwrap_or_else(|_| face.type1_path().to_path_buf());
        contents.push_str(&format!(
            "{} {} <\"{}\"\n",
            face.logical_name(),
            face.postscript_name(),
            path.display()
        ));
    }
    fs::write(map.path(), contents)
        .with_context(|| format!("cannot write {}", map.path().display()))?;
    Ok(Some(map))
}

fn font_search_path(document: &rutex::Document, font_dirs: &[PathBuf]) -> Option<OsString> {
    let mut directories = Vec::new();
    for dir in font_dirs {
        directories.push(dir.clone());
    }
    for (_, face) in document.fonts.faces() {
        if let Some(parent) = face.tfm_path().parent() {
            directories.push(parent.to_path_buf());
        }
    }
    directories.sort();
    directories.dedup();
    if directories.is_empty() {
        return None;
    }
    let mut entries = Vec::new();
    for dir in directories {
        let mut entry = dir.into_os_string();
        entry.push("//");
        entries.push(entry);
    }
    if let Some(existing) = env::var_os("TFMFONTS")
        && !existing.is_empty()
    {
        entries.push(existing);
    }
    let mut joined = env::join_paths(entries).ok()?;
    joined.push(":");
    Some(joined)
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempFile {
    path: PathBuf,
}

impl TempFile {
    fn new(stem: &str, extension: &str) -> Result<Self> {
        Self::new_in(&env::temp_dir(), stem, extension)
    }

    fn new_in(directory: &Path, stem: &str, extension: &str) -> Result<Self> {
        for _ in 0..100 {
            let nonce = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let clock = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos());
            let path = directory.join(format!(
                ".{stem}-{}-{clock}-{nonce}.{extension}",
                process::id()
            ));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(_) => return Ok(Self { path }),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("cannot create temporary file {}", path.display())
                    });
                }
            }
        }
        bail!("cannot create a unique temporary {stem} file")
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}
