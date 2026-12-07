use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn git_latest_tag() -> Option<String> {
    let out = Command::new("git")
        .args(["describe", "--tags", "--abbrev=0"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?;
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn resolve_app_version() -> (String, (u16, u16, u16, u16)) {
    let raw = env::var("RAWPICKER_VERSION")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            let git_ref = env::var("GITHUB_REF").ok()?;
            if git_ref.starts_with("refs/tags/v") {
                env::var("GITHUB_REF_NAME")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            } else {
                None
            }
        })
        .or_else(git_latest_tag)
        .or_else(|| env::var("CARGO_PKG_VERSION").ok())
        .unwrap_or_else(|| "0.1.0".to_string());

    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let sanitized: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_graphic() && !matches!(c, '"' | '\\'))
        .collect();
    let display = if sanitized.is_empty() {
        "0.1.0".to_string()
    } else {
        sanitized
    };

    let core = display.split(['-', '+']).next().unwrap_or("0.1.0");
    let mut parts = core.split('.').map(|s| s.parse::<u16>().unwrap_or(0));
    let quad = (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    );
    (display, quad)
}

fn render_rc_with_version(template: &str, ver_str: &str, quad: (u16, u16, u16, u16)) -> String {
    let mut out = String::with_capacity(template.len() + 64);
    let (maj, min, pat, bld) = quad;
    for line in template.lines() {
        let trimmed = line.trim_start();
        let indent = &line[..line.len() - trimmed.len()];
        if trimmed.starts_with("FILEVERSION ") {
            out.push_str(&format!("{indent}FILEVERSION {maj},{min},{pat},{bld}\n"));
        } else if trimmed.starts_with("PRODUCTVERSION ") {
            out.push_str(&format!("{indent}PRODUCTVERSION {maj},{min},{pat},{bld}\n"));
        } else if trimmed.starts_with("VALUE \"FileVersion\",") {
            out.push_str(&format!("{indent}VALUE \"FileVersion\", \"{ver_str}\\0\"\n"));
        } else if trimmed.starts_with("VALUE \"ProductVersion\",") {
            out.push_str(&format!(
                "{indent}VALUE \"ProductVersion\", \"{ver_str}\\0\"\n"
            ));
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

fn main() {
    println!("cargo:rerun-if-changed=assets/rawpicker.rc");
    println!("cargo:rerun-if-changed=assets/rawpicker.ico");
    println!("cargo:rerun-if-changed=.git/HEAD");
    println!("cargo:rerun-if-changed=.git/refs/tags");
    println!("cargo:rerun-if-env-changed=RAWPICKER_VERSION");
    println!("cargo:rerun-if-env-changed=GITHUB_REF");
    println!("cargo:rerun-if-env-changed=GITHUB_REF_NAME");

    let (ver_str, quad) = resolve_app_version();
    println!("cargo:rustc-env=RAWPICKER_APP_VERSION={ver_str}");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let Ok(out_dir) = env::var("OUT_DIR") else {
        println!("cargo:warning=OUT_DIR not set; skipping Windows resource");
        return;
    };
    let manifest_dir = env::var("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."));
    let assets_dir = manifest_dir.join("assets");
    let template_rc_path = assets_dir.join("rawpicker.rc");
    let generated_rc_path = PathBuf::from(&out_dir).join("rawpicker.rc");
    let rc_path = match fs::read_to_string(&template_rc_path).and_then(|tpl| {
        let rendered = render_rc_with_version(&tpl, &ver_str, quad);
        fs::write(&generated_rc_path, rendered)
    }) {
        Ok(()) => generated_rc_path,
        Err(err) => {
            println!("cargo:warning=Failed to render versioned rawpicker.rc ({err}); using static template");
            template_rc_path
        }
    };

    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();

    if target_env == "msvc" {
        let out_res = PathBuf::from(&out_dir).join("rawpicker.res");
        for tool in ["rc.exe", "llvm-rc"] {
            let status = Command::new(tool)
                .arg("/fo")
                .arg(&out_res)
                .arg("/I")
                .arg(&assets_dir)
                .arg(&rc_path)
                .status();
            if let Ok(s) = status {
                if s.success() {
                    println!("cargo:rustc-link-arg-bin=rawpicker={}", out_res.display());
                    return;
                }
            }
        }
        println!("cargo:warning=Could not compile Windows resource (tried rc.exe, llvm-rc)");
    } else {
        let out_obj = PathBuf::from(&out_dir).join("rawpicker.o");
        let candidates: &[&str] = if target_arch == "x86_64" {
            &["x86_64-w64-mingw32-windres", "windres"]
        } else {
            &["windres"]
        };
        for &tool in candidates {
            let status = Command::new(tool)
                .arg("--input-format=rc")
                .arg("--output-format=coff")
                .arg("-I")
                .arg(&assets_dir)
                .arg(&rc_path)
                .arg(&out_obj)
                .status();
            if let Ok(s) = status {
                if s.success() {
                    println!("cargo:rustc-link-arg-bin=rawpicker={}", out_obj.display());
                    return;
                }
            }
        }
        println!(
            "cargo:warning=Could not compile Windows resource (tried {})",
            candidates.join(", ")
        );
    }
}
