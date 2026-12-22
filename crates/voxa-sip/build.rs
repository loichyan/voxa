use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

struct PjsipFlags {
    include_paths: Vec<PathBuf>,
    defines: Vec<(String, Option<String>)>,
}

fn main() {
    println!("cargo:rerun-if-changed=csrc/voxa_pjsip.h");
    println!("cargo:rerun-if-changed=csrc/voxa_pjsip.c");
    println!("cargo:rerun-if-env-changed=VOXA_PJSIP_DIR");

    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let pjsip_dir = env::var_os("VOXA_PJSIP_DIR").filter(|value| !value.is_empty());

    let flags = if pjsip_dir.is_some() || target_env == "msvc" {
        let dir = pjsip_dir.unwrap_or_else(|| {
            panic!("VOXA_PJSIP_DIR must point to a prebuilt pjproject >= 2.18 prefix on MSVC")
        });
        load_from_prefix(Path::new(&dir), &target_env)
    } else {
        let pj = pkg_config::Config::new()
            .atleast_version("2.18")
            .probe("libpjproject")
            .expect(
                "libpjproject >= 2.18 not found; run inside `nix develop`, set VOXA_PJSIP_DIR, or use the Voxa Containerfile",
            );
        PjsipFlags {
            include_paths: pj.include_paths,
            defines: pj.defines.into_iter().collect(),
        }
    };

    let mut build = cc::Build::new();
    build.file("csrc/voxa_pjsip.c").include("csrc");

    for path in &flags.include_paths {
        build.include(path);
    }
    for (key, val) in &flags.defines {
        build.define(key, val.as_deref());
    }
    if target_env == "msvc" {
        build.define("_CRT_SECURE_NO_WARNINGS", None);
    }

    build.warnings(true).compile("voxa_pjsip");
}

fn load_from_prefix(prefix: &Path, target_env: &str) -> PjsipFlags {
    let candidates = [
        prefix.join("lib").join("pkgconfig").join("libpjproject.pc"),
        prefix
            .join("lib64")
            .join("pkgconfig")
            .join("libpjproject.pc"),
    ];
    let pc_path = candidates
        .iter()
        .find(|path| path.is_file())
        .unwrap_or_else(|| {
            panic!(
                "libpjproject.pc not found under {} (checked lib/pkgconfig and lib64/pkgconfig)",
                prefix.display()
            )
        });
    println!("cargo:rerun-if-changed={}", pc_path.display());

    let content = fs::read_to_string(pc_path)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", pc_path.display()));
    let pcfiledir = pc_path
        .parent()
        .expect("libpjproject.pc has parent dir")
        .to_string_lossy()
        .replace('\\', "/");

    let mut vars = HashMap::new();
    vars.insert("pcfiledir".to_string(), pcfiledir);
    let mut fields = HashMap::new();

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((name, val)) = split_field(line) {
            fields.insert(name, expand_vars(val, &vars));
        } else if let Some((key, val)) = line.split_once('=') {
            let expanded = expand_vars(val.trim(), &vars);
            vars.insert(key.trim().to_string(), expanded);
        }
    }

    let version = fields
        .get("Version")
        .map(String::as_str)
        .unwrap_or_else(|| panic!("missing Version field in {}", pc_path.display()));
    ensure_min_version(version, (2, 18), pc_path);

    let mut include_paths = Vec::new();
    let mut defines = Vec::new();
    if let Some(cflags) = fields.get("Cflags") {
        let tokens = tokenize_flags(cflags);
        let mut iter = tokens.into_iter();
        while let Some(tok) = iter.next() {
            if tok == "-I" {
                if let Some(dir) = iter.next() {
                    include_paths.push(PathBuf::from(dir));
                }
            } else if let Some(dir) = tok.strip_prefix("-I") {
                if !dir.is_empty() {
                    include_paths.push(PathBuf::from(dir));
                }
            } else if let Some(def) = tok.strip_prefix("-D") {
                if def.is_empty() {
                    continue;
                }
                match def.split_once('=') {
                    Some((k, v)) => defines.push((k.to_string(), Some(v.to_string()))),
                    None => defines.push((def.to_string(), None)),
                }
            }
        }
    }

    let include_private = target_env == "msvc"
        || env::var("PKG_CONFIG_ALL_STATIC").as_deref() == Ok("1")
        || env::var("LIBPJPROJECT_STATIC").as_deref() == Ok("1");

    if let Some(libs) = fields.get("Libs") {
        emit_link_flags(libs, target_env);
    }
    if include_private && let Some(libs_private) = fields.get("Libs.private") {
        emit_link_flags(libs_private, target_env);
    }
    if target_env == "msvc" {
        // PJSIP 2.18's pjmedia/CMakeLists.txt omits oleaut32 from its DirectShow
        // link list, relying on CMake's default Windows standard libraries for
        // VariantInit/VariantClear used by dshow_dev.c.
        println!("cargo:rustc-link-lib=oleaut32");
    }

    PjsipFlags {
        include_paths,
        defines,
    }
}

fn split_field(line: &str) -> Option<(String, &str)> {
    let (name, rest) = line.split_once(':')?;
    if name.is_empty() || name.contains('=') || name.contains(' ') || name.contains('\\') {
        return None;
    }
    Some((name.trim().to_string(), rest.trim()))
}

fn expand_vars(input: &str, vars: &HashMap<String, String>) -> String {
    let mut current = input.to_string();
    for _ in 0..8 {
        let mut next = String::with_capacity(current.len());
        let mut rest = current.as_str();
        let mut changed = false;
        while let Some(start) = rest.find("${") {
            next.push_str(&rest[..start]);
            let after_start = &rest[start + 2..];
            let Some(end) = after_start.find('}') else {
                next.push_str(&rest[start..]);
                rest = "";
                break;
            };
            let var_name = &after_start[..end];
            if let Some(val) = vars.get(var_name) {
                next.push_str(val);
                changed = true;
            } else {
                next.push_str(&rest[start..start + 2 + end + 1]);
            }
            rest = &after_start[end + 1..];
        }
        next.push_str(rest);
        current = next;
        if !changed {
            break;
        }
    }
    current
}

fn ensure_min_version(version: &str, min: (u32, u32), pc_path: &Path) {
    let mut parts = version.split('.');
    let major = parts
        .next()
        .and_then(|p| p.parse::<u32>().ok())
        .unwrap_or_else(|| panic!("invalid Version {version:?} in {}", pc_path.display()));
    let minor = parts
        .next()
        .and_then(|p| p.parse::<u32>().ok())
        .unwrap_or(0);
    if (major, minor) < min {
        panic!(
            "libpjproject {version} in {} is older than required {}.{}",
            pc_path.display(),
            min.0,
            min.1
        );
    }
}

fn tokenize_flags(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        match quote {
            Some(q) => {
                if ch == '\\' && q == '"' && matches!(chars.peek(), Some('"')) {
                    if let Some(escaped) = chars.next() {
                        current.push(escaped);
                    }
                } else if ch == q {
                    quote = None;
                } else {
                    current.push(ch);
                }
            },
            None => {
                if ch == '"' || ch == '\'' {
                    quote = Some(ch);
                } else if ch.is_ascii_whitespace() {
                    if !current.is_empty() {
                        tokens.push(std::mem::take(&mut current));
                    }
                } else {
                    current.push(ch);
                }
            },
        }
    }

    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn emit_link_flags(flags: &str, target_env: &str) {
    let tokens = tokenize_flags(flags);
    let mut iter = tokens.into_iter();
    while let Some(tok) = iter.next() {
        if tok == "-L" {
            if let Some(dir) = iter.next() {
                println!("cargo:rustc-link-search=native={dir}");
            }
        } else if let Some(dir) = tok.strip_prefix("-L") {
            if !dir.is_empty() {
                println!("cargo:rustc-link-search=native={dir}");
            }
        } else if tok == "-l" {
            if let Some(name) = iter.next() {
                emit_link_lib(&name);
            }
        } else if let Some(name) = tok.strip_prefix("-l") {
            if !name.is_empty() {
                emit_link_lib(name);
            }
        } else if tok == "-F" {
            if let Some(dir) = iter.next() {
                println!("cargo:rustc-link-search=framework={dir}");
            }
        } else if let Some(dir) = tok.strip_prefix("-F") {
            if !dir.is_empty() {
                println!("cargo:rustc-link-search=framework={dir}");
            }
        } else if tok == "-framework" {
            if let Some(name) = iter.next() {
                println!("cargo:rustc-link-lib=framework={name}");
            }
        } else if tok == "-pthread" || tok.starts_with("-Wl,") || tok.starts_with('-') {
            continue;
        } else if let Some((search_dir, lib_name)) = parse_library_path(&tok, target_env) {
            if let Some(dir) = search_dir {
                println!("cargo:rustc-link-search=native={dir}");
            }
            emit_link_lib(&lib_name);
        }
    }
}

fn emit_link_lib(name: &str) {
    let trimmed = name
        .strip_suffix(".lib")
        .or_else(|| name.strip_suffix(".LIB"))
        .unwrap_or(name);
    if !trimmed.is_empty() {
        println!("cargo:rustc-link-lib={trimmed}");
    }
}

fn parse_library_path(token: &str, target_env: &str) -> Option<(Option<String>, String)> {
    let path = Path::new(token);
    let file_name = path.file_name()?.to_str()?;
    let lower = file_name.to_ascii_lowercase();

    let lib_name = if lower.ends_with(".lib") {
        file_name[..file_name.len() - 4].to_string()
    } else if target_env != "msvc"
        && let Some(rest) = file_name.strip_prefix("lib")
        && let Some(stem) = rest
            .strip_suffix(".a")
            .or_else(|| rest.strip_suffix(".so"))
            .or_else(|| rest.strip_suffix(".dylib"))
    {
        stem.to_string()
    } else {
        return None;
    };

    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.to_string_lossy().into_owned());
    Some((parent, lib_name))
}
