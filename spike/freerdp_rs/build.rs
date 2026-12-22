//! 构建脚本：调用 bindgen 生成绑定，并把 FreeRDP 静态库与 macOS 框架挂到链接器上。

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// 在 vendor/dist 下找 freerdp-macos-* 构建产物目录
fn find_freerdp_prefix(root: &Path) -> PathBuf {
    let dist = root.join("vendor/dist");

    let mut candidates: Vec<PathBuf> = fs::read_dir(&dist)
        .unwrap_or_else(|e| panic!("无法读取 {}：{e}", dist.display()))
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|p| {
            p.is_dir()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("freerdp-macos-"))
        })
        .collect();

    candidates.sort();
    candidates.pop().unwrap_or_else(|| {
        panic!(
            "在 {} 下找不到 freerdp-macos-* 产物，请先执行 scripts/build-freerdp.sh",
            dist.display()
        )
    })
}

fn brew_prefix(formula: &str) -> Option<PathBuf> {
    let out = Command::new("brew")
        .arg("--prefix")
        .arg(formula)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let path = String::from_utf8(out.stdout).ok()?;
    let path = path.trim();
    if path.is_empty() {
        None
    } else {
        Some(PathBuf::from(path))
    }
}

fn main() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest
        .parent()
        .and_then(Path::parent)
        .expect("工程目录结构异常")
        .to_path_buf();

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("缺少 OUT_DIR"));
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();

    println!("cargo:rerun-if-changed=wrapper.h");
    println!("cargo:rerun-if-changed=build.rs");

    // ---- 交叉 check：目标平台与宿主不同时跳过 bindgen 与链接配置 ----
    // bindgen 需要按【目标平台】解析头文件，而 FreeRDP 的头会一路 include 系统头，
    // macOS 上没有 Windows SDK 那一套，直接报 `'stdlib.h' file not found`。
    // 跳过之后 cargo check 仍能做 Rust 侧检查，但这个 crate 的真实 Windows 兼容性
    // 必须在 S11 的 Windows 机器上验证。纯 Rust crate 不受此限制。
    if target_os != "macos" {
        println!(
            "cargo:warning=目标平台 {target_os} 与宿主不同，跳过 bindgen 与链接配置；\
             本 crate 的跨平台兼容性需在 Windows 机器上验证"
        );
        fs::write(out_dir.join("bindings.rs"), "// 交叉 check：未生成绑定\n")
            .expect("写占位 bindings.rs 失败");
        return;
    }

    let prefix = find_freerdp_prefix(&root);
    let inc_freerdp = prefix.join("include/freerdp3");
    let inc_winpr = prefix.join("include/winpr3");
    let libdir = prefix.join("lib");

    println!("cargo:prefix={}", prefix.display());

    // ---------- bindgen ----------
    let bindings = bindgen::Builder::default()
        .header(manifest.join("wrapper.h").display().to_string())
        .clang_arg(format!("-I{}", inc_freerdp.display()))
        .clang_arg(format!("-I{}", inc_winpr.display()))
        // 只放行本次验证要用的极少符号，避免一次性拖进整个 FreeRDP ABI
        .allowlist_function("freerdp_get_version_string")
        .allowlist_function("freerdp_get_version")
        .allowlist_function("freerdp_settings_new")
        .allowlist_function("freerdp_settings_free")
        .allowlist_type("rdpSettings")
        .layout_tests(false)
        .generate()
        .expect("bindgen 生成绑定失败");

    bindings
        .write_to_file(out_dir.join("bindings.rs"))
        .expect("写入 bindings.rs 失败");

    // ---------- 链接 ----------
    // 静态库之间有依赖，顺序：依赖方在前
    println!("cargo:rustc-link-search=native={}", libdir.display());
    println!(
        "cargo:rustc-link-search=native={}",
        prefix.join("lib/freerdp3").display()
    );
    println!("cargo:rustc-link-lib=static=freerdp-client3");
    println!("cargo:rustc-link-lib=static=freerdp3");
    println!("cargo:rustc-link-lib=static=winpr3");

    // OpenSSL：FreeRDP 静态库自身无法解析，需外部提供
    if let Some(ossl) = brew_prefix("openssl@3") {
        println!(
            "cargo:rustc-link-search=native={}",
            ossl.join("lib").display()
        );
        println!("cargo:rerun-if-env-changed=PATH");
    } else {
        println!("cargo:warning=未找到 brew 的 openssl@3，链接可能失败");
    }
    println!("cargo:rustc-link-lib=dylib=ssl");
    println!("cargo:rustc-link-lib=dylib=crypto");
    println!("cargo:rustc-link-lib=dylib=z");

    // winpr 硬依赖的 macOS 系统框架
    for framework in [
        "CoreFoundation",
        "Security",
        "SystemConfiguration",
        "CoreServices",
        "IOKit",
        "Foundation",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}
