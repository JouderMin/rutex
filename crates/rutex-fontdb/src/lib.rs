//! Built-in font file lookup for `rutex`.
//!
//! The searcher understands `RUTEX_FONT_PATH`, kpathsea-style environment
//! variables and `texmf.cnf`, TeX Live's `ls-R` filename databases, and a
//! deterministic recursive filesystem fallback. It never starts external
//! programs.

#![warn(missing_docs)]

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

type LsRCache = Arc<Mutex<HashMap<PathBuf, Option<Arc<String>>>>>;

/// Locates font files using explicit directories and built-in TeX search rules.
#[derive(Debug, Clone)]
pub struct FontSearcher {
    direct_dirs: Vec<PathBuf>,
    plans: SearchPlans,
    ls_r_cache: LsRCache,
}

impl FontSearcher {
    /// Creates a searcher.
    ///
    /// `font_dirs` are checked first, followed by `RUTEX_FONT_PATH`. When
    /// `use_texmf` is true, built-in TeX environment and tree discovery runs
    /// last.
    pub fn new(font_dirs: Vec<PathBuf>, use_texmf: bool) -> Self {
        let mut direct_dirs = font_dirs;
        if let Some(paths) = env::var_os("RUTEX_FONT_PATH") {
            direct_dirs.extend(env::split_paths(&paths));
        }
        let plans = if use_texmf {
            build_system_plans()
        } else {
            SearchPlans::default()
        };
        Self {
            direct_dirs,
            plans,
            ls_r_cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Locates a font file such as `cmr10` with extension `tfm` or `pfb`.
    pub fn locate_font(&self, logical_name: &str, extension: &str) -> Option<PathBuf> {
        self.locate(&format!("{logical_name}.{extension}"), extension)
    }

    /// Locates a filename, selecting TeX search paths from its extension.
    pub fn locate(&self, filename: &str, extension: &str) -> Option<PathBuf> {
        for directory in &self.direct_dirs {
            let candidate = directory.join(filename);
            if candidate.is_file() {
                return Some(candidate);
            }
        }

        let locations = match extension.to_ascii_lowercase().as_str() {
            "tfm" => &self.plans.tfm,
            "pfb" => &self.plans.pfb,
            _ => return None,
        };
        for location in locations {
            match location {
                SearchLocation::Direct(directory) => {
                    let candidate = directory.join(filename);
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
                SearchLocation::Recursive(directory) => {
                    if let Some(path) = find_recursive(directory, filename, &self.ls_r_cache) {
                        return Some(path);
                    }
                }
            }
        }
        None
    }

    /// Returns the directories and TeX search roots in lookup order.
    pub fn searched_locations(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut locations = Vec::new();
        let mut add = |path: &Path| {
            let text = path.display().to_string();
            if seen.insert(text.clone()) {
                locations.push(text);
            }
        };
        for path in &self.direct_dirs {
            add(path);
        }
        for plan in [&self.plans.tfm, &self.plans.pfb] {
            for location in plan {
                match location {
                    SearchLocation::Direct(path) | SearchLocation::Recursive(path) => add(path),
                }
            }
        }
        locations
    }

    #[cfg(test)]
    fn from_directories_and_plans(
        direct_dirs: Vec<PathBuf>,
        tfm: Vec<SearchLocation>,
        pfb: Vec<SearchLocation>,
    ) -> Self {
        Self {
            direct_dirs,
            plans: SearchPlans { tfm, pfb },
            ls_r_cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

#[derive(Debug, Clone, Default)]
struct SearchPlans {
    tfm: Vec<SearchLocation>,
    pfb: Vec<SearchLocation>,
}

#[derive(Debug, Clone)]
enum SearchLocation {
    Direct(PathBuf),
    Recursive(PathBuf),
}

fn build_system_plans() -> SearchPlans {
    let discovery = discover_texmf();
    SearchPlans {
        tfm: format_plan("TFMFONTS", "fonts/tfm", &discovery),
        pfb: format_plan("T1FONTS", "fonts/type1", &discovery),
    }
}

fn format_plan(
    variable: &str,
    default_suffix: &str,
    discovery: &TexmfDiscovery,
) -> Vec<SearchLocation> {
    if let Some(value) = lookup_variable(variable, &discovery.variables)
        && !value.trim().is_empty()
    {
        let expanded = expand_variables(&value, &discovery.variables, 0);
        let expanded = expand_tilde(&expanded);
        let locations: Vec<_> = expand_braces(&expanded)
            .into_iter()
            .flat_map(|entry| parse_search_entry(&entry))
            .collect();
        if !locations.is_empty() {
            return locations;
        }
    }

    let mut locations = vec![SearchLocation::Direct(PathBuf::from("."))];
    for root in &discovery.roots {
        let candidate = root.join(default_suffix);
        if candidate.is_dir() {
            locations.push(SearchLocation::Recursive(candidate));
        }
    }
    locations
}

fn parse_search_entry(entry: &str) -> Vec<SearchLocation> {
    let mut locations = Vec::new();
    for raw in entry.split([':', ';']) {
        let mut path = raw.trim();
        while let Some(rest) = path.strip_prefix('!') {
            path = rest;
        }
        if path.is_empty() {
            continue;
        }
        let recursive = path.contains("//");
        let normalized = path.replace("//", "/");
        let normalized = normalized.trim_end_matches('/');
        if normalized.is_empty() {
            continue;
        }
        let path = PathBuf::from(expand_tilde(normalized));
        locations.push(if recursive {
            SearchLocation::Recursive(path)
        } else {
            SearchLocation::Direct(path)
        });
    }
    locations
}

#[derive(Debug, Default)]
struct TexmfDiscovery {
    variables: HashMap<String, String>,
    roots: Vec<PathBuf>,
}

fn discover_texmf() -> TexmfDiscovery {
    let mut install_roots = discover_install_roots();
    if let Some(explicit) = env::var_os("TEXMFROOT") {
        let mut explicit_roots = Vec::new();
        for path in env::split_paths(&explicit) {
            if path.is_dir() {
                push_unique(&mut explicit_roots, path);
            }
        }
        explicit_roots.extend(install_roots);
        install_roots = explicit_roots;
    }

    let mut variables = HashMap::new();
    if let Some(root) = install_roots.first() {
        variables.insert("SELFAUTOPARENT".to_owned(), root.display().to_string());
        variables.insert(
            "SELFAUTODIR".to_owned(),
            root.join("bin").display().to_string(),
        );
        variables.insert(
            "SELFAUTOGRANDPARENT".to_owned(),
            root.parent().unwrap_or(root).display().to_string(),
        );
        if let Some(bin) = find_tex_bin_dir() {
            variables.insert("SELFAUTOLOC".to_owned(), bin.display().to_string());
        }
    }

    let mut config_files = Vec::new();
    if let Some(cnf) = env::var_os("TEXMFCNF") {
        let raw = cnf.to_string_lossy().into_owned();
        let expanded = expand_variables(&expand_tilde(&raw), &variables, 0);
        for entry in expand_braces(&expanded) {
            for part in entry.split([':', ';']) {
                let path = PathBuf::from(expand_tilde(part.trim()));
                if path.is_file() {
                    config_files.push(path);
                } else if path.is_dir() {
                    let candidate = path.join("texmf.cnf");
                    if candidate.is_file() {
                        config_files.push(candidate);
                    }
                }
            }
        }
    }
    for root in &install_roots {
        let user_config = root.join("texmf.cnf");
        if user_config.is_file() {
            config_files.push(user_config);
        }
        let distribution_config = root.join("texmf-dist/web2c/texmf.cnf");
        if distribution_config.is_file() {
            config_files.push(distribution_config);
        }
    }
    deduplicate_paths(&mut config_files);
    for config_file in config_files {
        if let Ok(contents) = fs::read_to_string(&config_file) {
            parse_texmf_cnf(&contents, &mut variables);
        }
    }

    let mut roots = Vec::new();
    for keyword in [
        "TEXMFCONFIG",
        "TEXMFVAR",
        "TEXMFHOME",
        "TEXMFLOCAL",
        "TEXMFSYSCONFIG",
        "TEXMFSYSVAR",
        "TEXMFMAIN",
        "TEXMFDIST",
    ] {
        if let Some(value) = lookup_variable(keyword, &variables) {
            let expanded = expand_tilde(&expand_variables(&value, &variables, 0));
            for entry in expand_braces(&expanded) {
                for part in entry.split([':', ';']) {
                    let path = PathBuf::from(part.trim().trim_start_matches('!'));
                    if !path.as_os_str().is_empty() && path.is_dir() {
                        push_unique(&mut roots, path);
                    }
                }
            }
        }
    }
    for root in install_roots {
        push_unique(&mut roots, root);
    }
    TexmfDiscovery { variables, roots }
}

fn discover_install_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(path) = env::var_os("PATH") {
        for directory in env::split_paths(&path) {
            let Ok(canonical) = fs::canonicalize(&directory) else {
                continue;
            };
            for ancestor in canonical.ancestors().take(5) {
                if ancestor.join("texmf-dist").is_dir() {
                    push_unique(&mut roots, ancestor.to_path_buf());
                    break;
                }
            }
        }
    }

    if let Ok(root) = fs::canonicalize("/Library/TeX/Root")
        && root.join("texmf-dist").is_dir()
    {
        push_unique(&mut roots, root);
    }
    let mut parents = vec![
        PathBuf::from("/usr/local/texlive"),
        PathBuf::from("/opt/texlive"),
    ];
    if let Some(home) = env::var_os("HOME") {
        parents.push(PathBuf::from(&home).join("Library/texlive"));
        parents.push(PathBuf::from(&home).join(".TinyTeX"));
    }
    for parent in parents {
        add_install_children(&parent, &mut roots);
    }
    for direct in [
        "/usr/share/texlive",
        "/usr/share/texmf",
        "/Library/TeX/Local",
    ] {
        let path = PathBuf::from(direct);
        if path.join("texmf-dist").is_dir() || path.join("fonts").is_dir() {
            push_unique(&mut roots, path);
        }
    }
    roots
}

fn add_install_children(parent: &Path, roots: &mut Vec<PathBuf>) {
    if parent.join("texmf-dist").is_dir() {
        push_unique(roots, parent.to_path_buf());
    }
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    let mut children: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.join("texmf-dist").is_dir())
        .collect();
    children.sort_by(|left, right| right.file_name().cmp(&left.file_name()));
    for child in children {
        push_unique(roots, child);
    }
}

fn find_tex_bin_dir() -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .filter_map(|entry| fs::canonicalize(entry).ok())
        .find(|entry| {
            entry
                .ancestors()
                .take(5)
                .any(|ancestor| ancestor.join("texmf-dist").is_dir())
        })
}

fn parse_texmf_cnf(contents: &str, variables: &mut HashMap<String, String>) {
    let mut joined = String::new();
    let mut continued = false;
    for raw_line in contents.lines() {
        let line = raw_line.trim_end();
        let line = line.split('%').next().unwrap_or("").trim_start();
        if continued {
            joined.push_str(line);
        } else {
            joined.clear();
            joined.push_str(line);
        }
        continued = joined.ends_with('\\');
        if continued {
            joined.pop();
            continue;
        }
        if let Some((key, value)) = parse_assignment(&joined) {
            variables
                .entry(key.to_owned())
                .or_insert_with(|| value.to_owned());
        }
    }
}

fn parse_assignment(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('%') {
        return None;
    }
    let split = line
        .find(|character: char| character == '=' || character.is_whitespace())
        .unwrap_or(line.len());
    let key = &line[..split];
    if key.is_empty()
        || key.contains('.')
        || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return None;
    }
    let rest = line[split..].trim_start();
    let value = rest.strip_prefix('=').unwrap_or(rest).trim();
    (!value.is_empty()).then_some((key, value))
}

fn lookup_variable(name: &str, variables: &HashMap<String, String>) -> Option<String> {
    env::var(name)
        .ok()
        .filter(|value| !value.is_empty())
        .or_else(|| variables.get(name).cloned())
}

fn expand_variables(input: &str, variables: &HashMap<String, String>, depth: usize) -> String {
    if depth > 16 || !input.contains('$') {
        return input.to_owned();
    }
    let bytes = input.as_bytes();
    let mut output = String::with_capacity(input.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'$' {
            let character = input[index..]
                .chars()
                .next()
                .expect("index is on a character");
            output.push(character);
            index += character.len_utf8();
            continue;
        }
        let start = index;
        index += 1;
        let (name_start, name_end) = if bytes.get(index) == Some(&b'{') {
            let name_start = index + 1;
            let Some(close) = input[name_start..].find('}') else {
                output.push('$');
                index = start + 1;
                continue;
            };
            index = name_start + close + 1;
            (name_start, name_start + close)
        } else {
            let name_start = index;
            while index < bytes.len()
                && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_')
            {
                index += 1;
            }
            (name_start, index)
        };
        if name_start == name_end {
            output.push('$');
            continue;
        }
        let name = &input[name_start..name_end];
        if let Some(value) = lookup_variable(name, variables) {
            output.push_str(&expand_variables(&value, variables, depth + 1));
        }
    }
    output
}

fn expand_tilde(input: &str) -> String {
    if input == "~" {
        return env::var("HOME").unwrap_or_else(|_| input.to_owned());
    }
    if let Some(rest) = input.strip_prefix("~/")
        && let Ok(home) = env::var("HOME")
    {
        return PathBuf::from(home).join(rest).display().to_string();
    }
    input.to_owned()
}

fn expand_braces(input: &str) -> Vec<String> {
    let Some(open) = input.find('{') else {
        return vec![input.to_owned()];
    };
    let mut depth = 0usize;
    let mut close = None;
    for (offset, character) in input[open..].char_indices() {
        match character {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(open + offset);
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(close) = close else {
        return vec![input.to_owned()];
    };
    let prefix = &input[..open];
    let suffix = &input[close + 1..];
    split_top_level(&input[open + 1..close])
        .into_iter()
        .flat_map(|alternative| {
            let combined = format!("{prefix}{alternative}{suffix}");
            expand_braces(&combined)
        })
        .collect()
}

fn split_top_level(input: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (index, character) in input.char_indices() {
        match character {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(&input[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(&input[start..]);
    parts
}

fn find_recursive(base: &Path, filename: &str, cache: &LsRCache) -> Option<PathBuf> {
    let base = fs::canonicalize(base).unwrap_or_else(|_| base.to_path_buf());
    if !base.is_dir() {
        return None;
    }
    if let Some(tree_root) = find_ls_r_root(&base) {
        let index = load_ls_r(&tree_root, cache)?;
        let relative_base = base.strip_prefix(&tree_root).ok()?;
        let mut current = PathBuf::new();
        for line in index.lines() {
            if let Some(directory) = line.strip_suffix(':') {
                let directory = directory.strip_prefix("./").unwrap_or(directory);
                current = if directory == "." {
                    PathBuf::new()
                } else {
                    PathBuf::from(directory)
                };
                continue;
            }
            if line != filename || !current.starts_with(relative_base) {
                continue;
            }
            let candidate = tree_root.join(&current).join(filename);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    find_on_disk(&base, filename, &mut HashSet::new())
}

fn find_ls_r_root(base: &Path) -> Option<PathBuf> {
    for ancestor in base.ancestors() {
        if ancestor.join("ls-R").is_file() {
            return Some(ancestor.to_path_buf());
        }
    }
    None
}

fn load_ls_r(tree_root: &Path, cache: &LsRCache) -> Option<Arc<String>> {
    let mut cache = cache.lock().unwrap_or_else(|error| error.into_inner());
    cache
        .entry(tree_root.to_path_buf())
        .or_insert_with(|| {
            fs::read_to_string(tree_root.join("ls-R"))
                .ok()
                .map(Arc::new)
        })
        .clone()
}

fn find_on_disk(
    directory: &Path,
    filename: &str,
    visited: &mut HashSet<PathBuf>,
) -> Option<PathBuf> {
    let Ok(canonical) = fs::canonicalize(directory) else {
        return None;
    };
    if !visited.insert(canonical.clone()) {
        return None;
    }
    let entries = fs::read_dir(&canonical).ok()?;
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in &entries {
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_file()) && entry.file_name() == filename {
            return Some(path);
        }
    }
    for entry in entries {
        let path = entry.path();
        if fs::metadata(&path).is_ok_and(|metadata| metadata.is_dir())
            && let Some(found) = find_on_disk(&path, filename, visited)
        {
            return Some(found);
        }
    }
    None
}

fn deduplicate_paths(paths: &mut Vec<PathBuf>) {
    let mut seen = HashSet::new();
    paths.retain(|path| seen.insert(path.clone()));
}

fn push_unique(paths: &mut Vec<PathBuf>, path: PathBuf) {
    if !paths.contains(&path) {
        paths.push(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_tree(name: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock is after epoch")
            .as_nanos();
        let directory = env::temp_dir().join(format!(
            "rutex-fontdb-{name}-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir_all(&directory).unwrap();
        directory
    }

    #[test]
    fn finds_files_in_explicit_directories_before_texmf() {
        let directory = temp_tree("direct");
        let file = directory.join("sample.tfm");
        fs::write(&file, b"x").unwrap();
        let searcher = FontSearcher::from_directories_and_plans(
            vec![directory.clone()],
            Vec::new(),
            Vec::new(),
        );
        assert_eq!(searcher.locate_font("sample", "tfm"), Some(file));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn searches_recursive_directories_without_an_ls_r_database() {
        let directory = temp_tree("disk");
        let nested = directory.join("public/collection");
        fs::create_dir_all(&nested).unwrap();
        let file = nested.join("sample.pfb");
        fs::write(&file, b"x").unwrap();
        let searcher = FontSearcher::from_directories_and_plans(
            Vec::new(),
            Vec::new(),
            vec![SearchLocation::Recursive(directory.clone())],
        );
        let found = searcher.locate_font("sample", "pfb").unwrap();
        assert_eq!(
            fs::canonicalize(found).unwrap(),
            fs::canonicalize(file).unwrap()
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn uses_tex_live_ls_r_indexes_when_available() {
        let tree = temp_tree("lsr");
        let base = tree.join("fonts/tfm");
        let nested = base.join("public/cm");
        fs::create_dir_all(&nested).unwrap();
        let file = nested.join("indexed.tfm");
        fs::write(&file, b"x").unwrap();
        fs::write(
            tree.join("ls-R"),
            "% ls-R -- filename database for kpathsea\n./:\nfonts/\n./fonts/tfm/public/cm:\nindexed.tfm\n",
        )
        .unwrap();
        let searcher = FontSearcher::from_directories_and_plans(
            Vec::new(),
            vec![SearchLocation::Recursive(base)],
            Vec::new(),
        );
        let found = searcher.locate_font("indexed", "tfm").unwrap();
        assert_eq!(
            fs::canonicalize(found).unwrap(),
            fs::canonicalize(file).unwrap()
        );
        fs::remove_dir_all(tree).unwrap();
    }

    #[test]
    fn expands_kpathsea_variables_and_braces() {
        let mut variables = HashMap::new();
        variables.insert("ROOT".to_owned(), "/tmp/tex".to_owned());
        variables.insert("TREES".to_owned(), "/tmp/a,/tmp/b".to_owned());
        let expanded = expand_variables(".;{$TREES,$ROOT/fonts}/tfm//", &variables, 0);
        let entries: Vec<String> = expand_braces(&expanded)
            .into_iter()
            .flat_map(|entry| parse_search_entry(&entry))
            .map(|location| match location {
                SearchLocation::Direct(path) | SearchLocation::Recursive(path) => {
                    path.display().to_string()
                }
            })
            .collect();
        assert!(entries.contains(&".".to_owned()));
        assert!(entries.contains(&"/tmp/a/tfm".to_owned()));
        assert!(entries.contains(&"/tmp/b/tfm".to_owned()));
        assert!(entries.contains(&"/tmp/tex/fonts/tfm".to_owned()));
    }

    #[test]
    fn finds_computer_modern_in_the_installed_tex_tree() {
        let searcher = FontSearcher::new(Vec::new(), true);
        let tfm = searcher.locate_font("cmr10", "tfm").expect("cmr10.tfm");
        let pfb = searcher.locate_font("cmr10", "pfb").expect("cmr10.pfb");
        assert!(tfm.is_file());
        assert!(pfb.is_file());
    }
}
