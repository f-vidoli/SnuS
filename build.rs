use serde_json::Value;
use std::collections::BTreeSet;
use std::env;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug)]
struct Module {
    alias: String,
    kind: String,
    name: String,
    source: PathBuf,
}

fn main() -> Result<(), Box<dyn Error>> {
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);
    let out_dir = PathBuf::from(env::var("OUT_DIR")?);
    let mut modules = Vec::new();
    let mut aliases = BTreeSet::new();

    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=inputs");
    println!("cargo:rerun-if-changed=outputs");

    for (folder, expected_kind) in [("inputs", "input"), ("outputs", "output")] {
        let dir = root.join(folder);
        if !dir.exists() {
            continue;
        }
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let module_dir = entry.path();
            if !module_dir.is_dir() {
                continue;
            }
            let manifest_path = module_dir.join("manifest.json");
            if !manifest_path.exists() {
                continue;
            }
            println!("cargo:rerun-if-changed={}", manifest_path.display());

            let manifest: Value = serde_json::from_str(&fs::read_to_string(&manifest_path)?)?;
            let name = manifest
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{} missing string 'name'", manifest_path.display()))?;
            let kind = manifest
                .get("kind")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{} missing string 'kind'", manifest_path.display()))?;
            let runtime = manifest.get("runtime").and_then(Value::as_str);
            let entrypoint = manifest.get("entrypoint").and_then(Value::as_str);
            if kind != expected_kind {
                return Err(format!(
                    "{} declares kind '{}' but is in {}",
                    manifest_path.display(),
                    kind,
                    folder
                )
                .into());
            }

            if let Some(rt) = runtime {
                if rt != "rust" && rt != "python" {
                    return Err(format!(
                        "{} declares unsupported runtime '{}'; expected 'rust' or 'python'",
                        manifest_path.display(),
                        rt
                    )
                    .into());
                }
            }

            if runtime == Some("python") {
                find_python_source(&module_dir, name, entrypoint).ok_or_else(|| {
                    format!(
                        "python module '{}' needs {}.py, module.py, main.py, or configured entrypoint in {}",
                        name,
                        name,
                        module_dir.display()
                    )
                })?;
                continue;
            }

            let source = match find_source(&module_dir, name) {
                Some(source) => source,
                None if runtime.is_none()
                    && find_python_source(&module_dir, name, entrypoint).is_some() =>
                {
                    continue;
                }
                None => {
                    return Err(format!(
                        "module '{}' needs {}.rs, module.rs, lib.rs, main.rs (or {}.py, module.py, main.py) in {}",
                        name,
                        name,
                        name,
                        module_dir.display()
                    )
                    .into());
                }
            };
            println!("cargo:rerun-if-changed={}", source.display());

            let alias = alias(kind, name);
            if !aliases.insert(alias.clone()) {
                return Err(format!("duplicate module alias '{}'", alias).into());
            }
            let source = source.canonicalize()?;
            modules.push(Module {
                alias,
                kind: kind.to_string(),
                name: name.to_string(),
                source,
            });
        }
    }

    modules.sort_by(|left, right| {
        (left.kind.as_str(), left.name.as_str()).cmp(&(right.kind.as_str(), right.name.as_str()))
    });

    let mut generated = String::new();
    for module in &modules {
        generated.push_str(&format!(
            "#[path = {:?}]\nmod {};\n",
            module.source.to_string_lossy(),
            module.alias
        ));
    }
    generated.push_str(
        "\npub fn discovered_runtimes() -> Vec<crate::contracts::ModuleRuntime> {\n    vec![\n",
    );
    for module in &modules {
        generated.push_str(&format!(
            "        {{\n            let mut runtime = {}::runtime();\n            runtime.name = {:?}.to_string();\n            runtime.kind = {:?}.to_string();\n            runtime\n        }},\n",
            module.alias, module.name, module.kind
        ));
    }
    generated.push_str("    ]\n}\n\n");
    generated.push_str("pub async fn discovered_run(handle: crate::kernel::KernelHandle, manifest: crate::manifest::Manifest, registry: crate::registry::Registry) -> anyhow::Result<()> {\n");
    generated.push_str("    let key = (manifest.kind.clone(), manifest.name.clone());\n    match (key.0.as_str(), key.1.as_str()) {\n");
    for module in &modules {
        generated.push_str(&format!(
            "        ({:?}, {:?}) => {}::run(handle, manifest, registry).await,\n",
            module.kind, module.name, module.alias
        ));
    }
    generated.push_str("        _ => {\n            log::warn!(\"no runtime registered for {} module '{}'\", key.0, key.1);\n            std::future::pending::<()>().await;\n            Ok(())\n        }\n    }\n}\n");

    fs::write(out_dir.join("modules.rs"), generated)?;
    Ok(())
}

fn find_source(dir: &Path, name: &str) -> Option<PathBuf> {
    [
        format!("{}.rs", name),
        "module.rs".to_string(),
        "lib.rs".to_string(),
        "main.rs".to_string(),
    ]
    .iter()
    .map(|file| dir.join(file))
    .find(|path| path.is_file())
}

fn find_python_source(dir: &Path, name: &str, entrypoint: Option<&str>) -> Option<PathBuf> {
    if let Some(entry) = entrypoint.filter(|s| !s.trim().is_empty()) {
        let path = dir.join(entry);
        return path.is_file().then_some(path);
    }
    [
        format!("{}.py", name),
        "module.py".to_string(),
        "main.py".to_string(),
    ]
    .iter()
    .map(|file| dir.join(file))
    .find(|path| path.is_file())
}

fn alias(kind: &str, name: &str) -> String {
    let raw = format!("{}_{}", kind, name)
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect::<String>();
    if raw.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        format!("m_{}", raw)
    } else {
        raw
    }
}
