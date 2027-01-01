use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const PLAIN_CATCODES: &str = concat!(
    "\\catcode`\\{=1 \\catcode`\\}=2 \\catcode`\\$=3 \\catcode`\\&=4 ",
    "\\catcode`\\#=6 \\catcode`\\^=7 \\catcode`\\_=8 ",
    "\\catcode`\\~=13 \\catcode`\\@=11 ",
);

fn temp_directory(name: &str) -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock is before the Unix epoch")
        .as_nanos();
    let directory =
        std::env::temp_dir().join(format!("rutex-{name}-{}-{nonce}", std::process::id()));
    fs::create_dir_all(&directory).unwrap();
    directory
}

fn xdvipdfmx_path() -> PathBuf {
    if let Some(paths) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&paths) {
            let candidate = directory.join("xdvipdfmx");
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    for candidate in [
        "/Library/TeX/texbin/xdvipdfmx",
        "/usr/local/texlive/2026/bin/universal-darwin/xdvipdfmx",
        "/usr/local/texlive/2026/bin/x86_64-darwin/xdvipdfmx",
    ] {
        let path = PathBuf::from(candidate);
        if path.is_file() {
            return path;
        }
    }
    panic!("xdvipdfmx is required for CLI integration tests");
}

fn assert_valid_pdf(path: &Path) {
    let bytes = fs::read(path).unwrap();
    assert!(bytes.starts_with(b"%PDF-"));
    assert!(bytes.len() > 1000);
}

fn assert_xdv(path: &Path) -> Vec<u8> {
    let bytes = fs::read(path).unwrap();
    assert_eq!(&bytes[..2], &[247, 7]);
    bytes
}

#[test]
fn cli_writes_default_custom_xdv_and_converted_pdf_paths() {
    let directory = temp_directory("cli");
    let input = directory.join("sample.tex");
    fs::write(
        &input,
        format!("{PLAIN_CATCODES}\\font\\tenrm=cmr10\\font\\tenbf=cmbx10\\def\\rm{{\\tenrm}}\\def\\bf{{\\tenbf}}\\def\\title{{RuTeX}}\\bf \\title\\rm\\par Hello, world!\\message{{job=\\jobname}}\\bye"),
    )
    .unwrap();

    let default_status = Command::new(env!("CARGO_BIN_EXE_rutex"))
        .arg(&input)
        .status()
        .unwrap();
    assert!(default_status.success());
    assert_valid_pdf(&directory.join("sample.pdf"));
    assert!(
        fs::read_to_string(directory.join("sample.log"))
            .unwrap()
            .contains("job=sample")
    );

    let custom_output = directory.join("custom.pdf");
    let custom_status = Command::new(env!("CARGO_BIN_EXE_rutex"))
        .arg("-o")
        .arg(&custom_output)
        .arg(&input)
        .status()
        .unwrap();
    assert!(custom_status.success());
    assert_valid_pdf(&custom_output);

    let xdv_output = directory.join("custom.xdv");
    let xdv_status = Command::new(env!("CARGO_BIN_EXE_rutex"))
        .arg("--xdv")
        .arg("-o")
        .arg(&xdv_output)
        .arg(&input)
        .status()
        .unwrap();
    assert!(xdv_status.success());
    let xdv = assert_xdv(&xdv_output);
    assert!(xdv.windows(5).any(|bytes| bytes == b"cmr10"));
    assert!(xdv.windows(6).any(|bytes| bytes == b"cmbx10"));

    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn cli_streams_xdv_and_final_pdf_to_stdout() {
    let directory = temp_directory("stdout");
    let input = directory.join("sample.tex");
    fs::write(&input, "\\font\\tenrm=cmr10 \\tenrm streamed\\bye").unwrap();

    let xdv = Command::new(env!("CARGO_BIN_EXE_rutex"))
        .arg("--xdv")
        .arg("-o")
        .arg("-")
        .arg(&input)
        .output()
        .unwrap();
    assert!(xdv.status.success());
    assert_eq!(&xdv.stdout[..2], &[247, 7]);
    assert!(xdv.stderr.is_empty());

    let pdf = Command::new(env!("CARGO_BIN_EXE_rutex"))
        .arg("-o")
        .arg("-")
        .arg(&input)
        .output()
        .unwrap();
    assert!(
        pdf.status.success(),
        "{}",
        String::from_utf8_lossy(&pdf.stderr)
    );
    assert!(pdf.stdout.starts_with(b"%PDF-"));
    assert!(!pdf.stdout.windows(5).any(|bytes| bytes == b"wrote"));

    fs::remove_dir_all(directory).unwrap();
}

fn cm_font_directories() -> Vec<PathBuf> {
    let searcher = rutex::FontSearcher::new(Vec::new(), true);
    vec![
        searcher
            .locate_font("cmr10", "tfm")
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf(),
        searcher
            .locate_font("cmr10", "pfb")
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf(),
    ]
}

#[test]
fn cli_finds_tex_fonts_without_an_external_search_program() {
    let directory = temp_directory("builtin-search");
    let input = directory.join("builtin.tex");
    let output_xdv = directory.join("builtin.xdv");
    let output_pdf = directory.join("builtin.pdf");
    fs::write(
        &input,
        "\\font\\tenrm=cmr10\\tenrm Built-in Computer Modern search\\bye",
    )
    .unwrap();

    let xdv_status = Command::new(env!("CARGO_BIN_EXE_rutex"))
        .env("PATH", "/nonexistent")
        .env_remove("RUTEX_FONT_PATH")
        .env_remove("TFMFONTS")
        .env_remove("T1FONTS")
        .arg("--xdv")
        .arg("-o")
        .arg(&output_xdv)
        .arg(&input)
        .status()
        .unwrap();
    assert!(xdv_status.success());
    let xdv = assert_xdv(&output_xdv);
    assert!(xdv.windows(5).any(|bytes| bytes == b"cmr10"));

    let output = Command::new(env!("CARGO_BIN_EXE_rutex"))
        .env("PATH", "/nonexistent")
        .env_remove("RUTEX_FONT_PATH")
        .env_remove("TFMFONTS")
        .env_remove("T1FONTS")
        .arg("--driver")
        .arg(xdvipdfmx_path())
        .arg("-o")
        .arg(&output_pdf)
        .arg(&input)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_valid_pdf(&output_pdf);
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn cli_accepts_repeatable_font_directories_and_environment_search_paths() {
    let directory = temp_directory("cm-fonts");
    let input = directory.join("fonts.tex");
    fs::write(
        &input,
        format!("{PLAIN_CATCODES}\\font\\tenrm=cmr10 at 11pt\\font\\tenbf=cmbx10\\font\\tenit=cmti10\\def\\bf{{\\tenbf}}\\def\\it{{\\tenit}}\\tenrm office\\par {{\\bf Bold}} {{\\it Italic}}\\bye"),
    )
    .unwrap();
    let font_dirs = cm_font_directories();
    let driver = xdvipdfmx_path();

    let explicit_xdv = directory.join("explicit.xdv");
    let mut command = Command::new(env!("CARGO_BIN_EXE_rutex"));
    for font_dir in &font_dirs {
        command.arg("--font-dir").arg(font_dir);
    }
    let status = command
        .arg("--xdv")
        .arg("-o")
        .arg(&explicit_xdv)
        .arg(&input)
        .status()
        .unwrap();
    assert!(status.success());
    let explicit_bytes = assert_xdv(&explicit_xdv);
    assert!(explicit_bytes.windows(5).any(|bytes| bytes == b"cmr10"));
    assert!(explicit_bytes.windows(6).any(|bytes| bytes == b"cmbx10"));
    assert!(explicit_bytes.windows(6).any(|bytes| bytes == b"cmti10"));

    let environment_xdv = directory.join("environment.xdv");
    let status = Command::new(env!("CARGO_BIN_EXE_rutex"))
        .env("RUTEX_FONT_PATH", std::env::join_paths(&font_dirs).unwrap())
        .env("PATH", "/nonexistent")
        .arg("--xdv")
        .arg("-o")
        .arg(&environment_xdv)
        .arg(&input)
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(assert_xdv(&environment_xdv), explicit_bytes);

    let explicit_pdf = directory.join("explicit.pdf");
    let mut command = Command::new(env!("CARGO_BIN_EXE_rutex"));
    for font_dir in &font_dirs {
        command.arg("--font-dir").arg(font_dir);
    }
    let status = command
        .arg("--driver")
        .arg(&driver)
        .arg("-o")
        .arg(&explicit_pdf)
        .arg(&input)
        .status()
        .unwrap();
    assert!(status.success());
    assert_valid_pdf(&explicit_pdf);

    let environment_pdf = directory.join("environment.pdf");
    let status = Command::new(env!("CARGO_BIN_EXE_rutex"))
        .env("RUTEX_FONT_PATH", std::env::join_paths(&font_dirs).unwrap())
        .env("PATH", "/nonexistent")
        .arg("--driver")
        .arg(&driver)
        .arg("-o")
        .arg(&environment_pdf)
        .arg(&input)
        .status()
        .unwrap();
    assert!(status.success());
    assert_valid_pdf(&environment_pdf);

    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn cli_driver_loads_fonts_found_only_in_custom_directories() {
    let directory = temp_directory("custom-font");
    let font_dir = directory.join("fonts");
    fs::create_dir_all(&font_dir).unwrap();
    let searcher = rutex::FontSearcher::new(Vec::new(), true);
    fs::copy(
        searcher.locate_font("cmr10", "tfm").unwrap(),
        font_dir.join("rutexcmr.tfm"),
    )
    .unwrap();
    fs::copy(
        searcher.locate_font("cmr10", "pfb").unwrap(),
        font_dir.join("rutexcmr.pfb"),
    )
    .unwrap();
    let input = directory.join("custom.tex");
    fs::write(&input, "\\font\\custom=rutexcmr \\custom Custom font\\bye").unwrap();
    let output_pdf = directory.join("custom.pdf");

    let output = Command::new(env!("CARGO_BIN_EXE_rutex"))
        .env("PATH", "/nonexistent")
        .arg("--font-dir")
        .arg(&font_dir)
        .arg("--driver")
        .arg(xdvipdfmx_path())
        .arg("-o")
        .arg(&output_pdf)
        .arg(&input)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_valid_pdf(&output_pdf);
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn cli_reports_missing_fonts_without_writing_a_pdf() {
    let directory = temp_directory("missing-font");
    let input = directory.join("missing.tex");
    fs::write(
        &input,
        "\\font\\broken=definitely_not_a_real_cm_font\\broken text\\bye",
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_rutex"))
        .arg(&input)
        .output()
        .unwrap();

    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("cannot find definitely_not_a_real_cm_font.tfm"));
    assert!(!directory.join("missing.pdf").exists());

    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn cli_reports_source_errors_with_a_failing_exit_code() {
    let directory = temp_directory("error");
    let input = directory.join("broken.tex");
    fs::write(&input, "\\font\\tenrm=cmr10\\tenrm ok\n\\unknown").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_rutex"))
        .arg(&input)
        .output()
        .unwrap();

    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("line 2, column 1: undefined control sequence \\unknown"));
    assert!(!directory.join("broken.pdf").exists());

    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn cli_reports_missing_xdvipdfmx_without_replacing_output() {
    let directory = temp_directory("missing-driver");
    let input = directory.join("sample.tex");
    fs::write(&input, "\\font\\tenrm=cmr10 \\tenrm text\\bye").unwrap();
    let output_pdf = directory.join("sample.pdf");
    fs::write(&output_pdf, b"previous output").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_rutex"))
        .arg("--driver")
        .arg(directory.join("missing-xdvipdfmx"))
        .arg("-o")
        .arg(&output_pdf)
        .arg(&input)
        .output()
        .unwrap();

    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("cannot execute xdvipdfmx driver"));
    assert_eq!(fs::read(&output_pdf).unwrap(), b"previous output");
    fs::remove_dir_all(directory).unwrap();
}
