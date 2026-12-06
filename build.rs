use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/rawpicker.rc");
    println!("cargo:rerun-if-changed=assets/rawpicker.ico");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let Ok(out_dir) = env::var("OUT_DIR") else {
        println!("cargo:warning=OUT_DIR not set; skipping Windows icon resource");
        return;
    };
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let rc_path = PathBuf::from("assets").join("rawpicker.rc");

    if target_env == "msvc" {
        let out_res = PathBuf::from(&out_dir).join("rawpicker_icon.res");
        for tool in ["rc.exe", "llvm-rc"] {
            let status = Command::new(tool)
                .arg("/fo")
                .arg(&out_res)
                .arg("/I")
                .arg("assets")
                .arg(&rc_path)
                .status();
            if let Ok(s) = status {
                if s.success() {
                    println!(
                        "cargo:rustc-link-arg-bin=rawpicker_gui={}",
                        out_res.display()
                    );
                    return;
                }
            }
        }
        println!(
            "cargo:warning=Could not compile Windows icon resource (tried rc.exe, llvm-rc)"
        );
    } else {
        let out_obj = PathBuf::from(&out_dir).join("rawpicker_icon.o");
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
                .arg("assets")
                .arg(&rc_path)
                .arg(&out_obj)
                .status();
            if let Ok(s) = status {
                if s.success() {
                    println!(
                        "cargo:rustc-link-arg-bin=rawpicker_gui={}",
                        out_obj.display()
                    );
                    return;
                }
            }
        }
        println!(
            "cargo:warning=Could not compile Windows icon resource (tried {})",
            candidates.join(", ")
        );
    }
}
