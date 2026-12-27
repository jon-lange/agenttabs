use std::{collections::BTreeMap, fs, process::Command};

const TABLE: &str = "scripts/ratchets.tsv";
const MAX_FILE_LINES: usize = 1500;

fn tracked() -> Vec<String> {
    let out = Command::new("git").args(["ls-files", "--cached", "--others", "--exclude-standard"]).output().unwrap();
    let names = String::from_utf8(out.stdout).unwrap();
    names.lines().filter(|p| !p.starts_with("docs/") && fs::metadata(p).is_ok()).map(str::to_owned).collect()
}

fn is_comment(kind: &str, line: &str) -> bool {
    let line = line.trim_start();
    match kind {
        "rs" | "js" | "cjs" | "mjs" => {
            line.starts_with("//")
                || line.starts_with("/*")
                || [";", ","].iter().any(|end| line.contains(&format!("{end} // ")))
        }
        "sh" => line.starts_with('#') && !line.starts_with("#!") || line.contains("  # "),
        _ => false,
    }
}

fn counts() -> BTreeMap<String, usize> {
    let mut found = BTreeMap::new();
    for path in tracked() {
        let kind = path.rsplit('.').next().unwrap().to_owned();
        if !["rs", "js", "cjs", "mjs", "sh"].contains(&kind.as_str()) {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.lines().count() <= MAX_FILE_LINES, "{path} is over {MAX_FILE_LINES} lines; split it by concern");
        *found.entry(format!("comments {kind}")).or_default() += text.lines().filter(|l| is_comment(&kind, l)).count();
        if path != "tests/ratchets.rs" {
            *found.entry("suppressions".into()).or_default() +=
                text.matches("#[allow(").count() + text.matches("#[expect(").count();
        }
        if path.starts_with("src/") && kind == "rs" {
            let shipped = text.split("#[cfg(test)]").next().unwrap();
            *found.entry("sleeps in src".into()).or_default() += shipped.matches("thread::sleep(").count();
        }
    }
    found
}

#[test]
fn debts_only_shrink() {
    let table = fs::read_to_string(TABLE).unwrap();
    let caps: BTreeMap<_, _> =
        table.lines().map(|l| l.split_once('\t').unwrap()).map(|(k, n)| (k, n.parse::<usize>().unwrap())).collect();
    let found = counts();
    assert!(!found.is_empty(), "the ratchet read no files");
    let wrong: Vec<_> = found
        .iter()
        .filter(|(k, n)| caps.get(k.as_str()).copied().unwrap_or(0) != **n)
        .map(|(k, n)| format!("{k}: {n}, cap {}", caps.get(k.as_str()).unwrap_or(&0)))
        .collect();
    assert!(
        wrong.is_empty(),
        "{}\nOver a cap: say it in a name, a type, a test or an error message, and never raise the cap. Under it: lower the cap in {TABLE}.",
        wrong.join("\n")
    );
}

#[test]
fn engine_layers_only_depend_on_earlier_modules() {
    const ORDER: [&str; 7] = ["browser", "state", "page", "parking", "capture", "input", "steps"];
    let root = fs::read_to_string("src/engine.rs").unwrap();
    for module in root.lines().filter(|line| line.ends_with(';')).filter_map(|line| line.strip_prefix("mod ")) {
        assert!(ORDER.contains(&module.trim_end_matches(';')), "place {module} in the engine layer order");
    }
    let sources = ORDER.map(|name| fs::read_to_string(format!("src/engine/{name}.rs")).unwrap());
    for (i, source) in sources.iter().enumerate() {
        let lower = ORDER[i];
        for (higher, code) in ORDER.iter().zip(&sources).skip(i + 1) {
            assert!(!source.contains(&format!("{higher}::")), "{lower} cannot import higher layer {higher}");
            for line in code.lines().filter_map(|line| line.trim().strip_prefix("pub(super) fn ")) {
                let (name, _) = line.split_once('(').unwrap();
                assert!(!source.contains(&format!(".{name}(")), "{lower} cannot call {higher}::{name} above it");
            }
        }
    }
}
