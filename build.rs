use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    // The wrapper hashes content, including edits with preserved timestamps.
    // Track it when compiling this script as well as when running it. Rerunning
    // an old script does not recompile edits whose timestamps were preserved.
    let _ = option_env!("HIMIND_BUILD_INPUT_HASH");
    println!("cargo:rerun-if-env-changed=HIMIND_BUILD_INPUT_HASH");
    println!("cargo:rerun-if-env-changed=HIMIND_SIGNING_PUBLIC_KEY_PATH");
    println!("cargo:rerun-if-env-changed=HIMIND_SIGNING_KEY_ID");
    println!("cargo:rerun-if-env-changed=HIMIND_EXTENSION_SIGNING_PUBLIC_KEY_PATH");
    println!("cargo:rerun-if-env-changed=HIMIND_EXTENSION_SIGNING_KEY_ID");
    // An unchanged path can receive a rotated public key. Track its contents,
    // so Cargo cannot reuse a binary with the previous trust root.
    for variable in [
        "HIMIND_SIGNING_PUBLIC_KEY_PATH",
        "HIMIND_EXTENSION_SIGNING_PUBLIC_KEY_PATH",
    ] {
        if let Some(path) = std::env::var_os(variable) {
            println!("cargo:rerun-if-changed={}", Path::new(&path).display());
        }
    }
    println!("cargo:rerun-if-changed=icons/icon.ico");
    // Windows agent threads run long-lived orchestration work (Dashboard
    // heartbeat/polling, plugin reconciliation, Skill rendering).  The MSVC
    // default 1 MiB main-thread reserve is too small for deep-but-legitimate
    // call chains in debug builds: the agent previously died with
    // STATUS_STACK_OVERFLOW (0xc00000fd) inside __chkstk.  Reserve 8 MiB.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg=/STACK:8388608");
    }
    write_embedded_update_key();
    write_embedded_extension_key();
    write_embedded_build();

    let icon_path = Path::new("icons/icon.ico");
    if !icon_path.exists() {
        fs::create_dir_all("icons").expect("failed to create icons dir");
        fs::write(icon_path, generate_ico()).expect("failed to write icon.ico");
    }
    let attributes = tauri_build::Attributes::new().plugin(
        "personal-im",
        tauri_build::InlinedPlugin::new().commands(&["pairing", "chat", "workspace"]),
    );
    let attributes = if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        attributes.windows_attributes(octop_notice_resources())
    } else {
        attributes
    };
    tauri_build::try_build(attributes).expect("failed to build Agent Tauri resources");
}

fn octop_notice_resources() -> tauri_build::WindowsAttributes {
    // Every Windows package carries the Agent executable, including self-updates.
    // Keep the notice with the code when the updater replaces only the binaries.
    let root = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("missing crate root"));
    let mut resources = tauri_build::WindowsAttributes::new();
    for (name, file) in [
        (
            "HIMIND_OCTOP_GATEWAY_MIT",
            "third-party/octop-gateway/MIT-LICENSE.txt",
        ),
        (
            "HIMIND_OCTOP_GATEWAY_ATTRIBUTION",
            "third-party/octop-gateway/README.md",
        ),
        ("HIMIND_MAGPIE_MIT", "third-party/magpie/MIT-LICENSE.txt"),
        ("HIMIND_MAGPIE_ATTRIBUTION", "third-party/magpie/README.md"),
        (
            "HIMIND_CCS_AGY_MIT",
            "third-party/cc-switch-agy/MIT-LICENSE.txt",
        ),
        (
            "HIMIND_CCS_AGY_ATTRIBUTION",
            "third-party/cc-switch-agy/README.md",
        ),
    ] {
        println!("cargo:rerun-if-changed={file}");
        let path = root.join(file).display().to_string().replace('\\', "\\\\");
        resources = resources.append_rc_content(format!("{name} RCDATA \"{path}\""));
    }
    resources
}

/// 内嵌官方扩展签名公钥。
///
/// 官方 GitHub 扩展源固定用 `himind-extension-production-2026` 验签。只靠安装器
/// 把公钥写进 `trusted-keys`，任何一次构建参数漏配都会让所有用户看到
/// 「未找到受信的签名公钥」，而且只能靠重装恢复；写进二进制以后升级即修复。
fn write_embedded_extension_key() {
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR is required"));
    let public_key = std::env::var_os("HIMIND_EXTENSION_SIGNING_PUBLIC_KEY_PATH")
        .and_then(|path| fs::read_to_string(path).ok())
        .unwrap_or_default();
    let key_id = std::env::var("HIMIND_EXTENSION_SIGNING_KEY_ID").unwrap_or_default();
    let configured = !public_key.trim().is_empty() && !key_id.trim().is_empty();
    fs::write(
        out_dir.join("embedded-extension-public-key.pem"),
        if configured {
            public_key
        } else {
            String::new()
        },
    )
    .expect("failed to write embedded extension public key");
    fs::write(
        out_dir.join("embedded-extension-key-id.txt"),
        if configured { key_id } else { String::new() },
    )
    .expect("failed to write embedded extension key id");
}

/// 构建来源标记：区分正式发版与本地构建。
///
/// 本地构建和正式版常常同为 `0.3.91`，只看版本号无法判断「现在跑的是哪一版」，
/// 排查问题会先浪费在确认二进制上。这里把渠道与提交号写进二进制，供
/// `/health` 与「关于」显示。
fn write_embedded_build() {
    println!("cargo:rerun-if-env-changed=HIMIND_BUILD_CHANNEL");
    // In linked worktrees and submodules .git is a file. Ask Git for the real
    // HEAD/current branch/shared refs instead of assuming .git/refs/heads/main.
    let mut git_inputs = vec!["HEAD".to_string(), "packed-refs".to_string()];
    if let Ok(output) = std::process::Command::new("git")
        .args(["symbolic-ref", "-q", "HEAD"])
        .output()
    {
        if output.status.success() {
            git_inputs.push(String::from_utf8_lossy(&output.stdout).trim().to_string());
        }
    }
    for input in git_inputs {
        if let Ok(output) = std::process::Command::new("git")
            .args(["rev-parse", "--path-format=absolute", "--git-path", &input])
            .output()
        {
            if output.status.success() {
                let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
                if Path::new(&path).is_file() {
                    println!("cargo:rerun-if-changed={path}");
                }
            }
        }
    }
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR is required"));
    let channel = std::env::var("HIMIND_BUILD_CHANNEL")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "release".to_string());
    let commit = std::process::Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .unwrap_or_default();
    let payload = format!(
        "{{\"channel\":\"{}\",\"commit\":\"{}\"}}",
        channel.replace('"', ""),
        commit.replace('"', "")
    );
    fs::write(out_dir.join("embedded-build.json"), payload)
        .expect("failed to write embedded build marker");
}

fn write_embedded_update_key() {
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR is required"));
    let public_key = std::env::var_os("HIMIND_SIGNING_PUBLIC_KEY_PATH")
        .and_then(|path| fs::read_to_string(path).ok())
        .unwrap_or_default();
    let key_id = std::env::var("HIMIND_SIGNING_KEY_ID").unwrap_or_default();
    let configured = !public_key.trim().is_empty() && !key_id.trim().is_empty();
    fs::write(
        out_dir.join("embedded-update-public-key.pem"),
        if configured {
            public_key
        } else {
            String::new()
        },
    )
    .expect("failed to write embedded update public key");
    fs::write(
        out_dir.join("embedded-update-key-id.txt"),
        if configured { key_id } else { String::new() },
    )
    .expect("failed to write embedded update key id");
}

fn generate_ico() -> Vec<u8> {
    let w: u32 = 32;
    let h: u32 = 32;
    let pixel_bytes = (w * h * 4) as usize;
    let bmp_header_size: usize = 40;
    let and_mask_row = (w.div_ceil(32) * 4) as usize;
    let and_mask_size = and_mask_row * h as usize;
    let image_data_size = bmp_header_size + pixel_bytes + and_mask_size;
    let data_offset: u32 = 6 + 16;

    let mut buf = Vec::with_capacity(data_offset as usize + image_data_size);

    // ICO header
    buf.extend_from_slice(&[0, 0]); // reserved
    buf.extend_from_slice(&[1, 0]); // type = icon
    buf.extend_from_slice(&[1, 0]); // count = 1

    // directory entry
    buf.push(w as u8); // width
    buf.push(h as u8); // height
    buf.push(0); // color count
    buf.push(0); // reserved
    buf.extend_from_slice(&[1, 0]); // planes
    buf.extend_from_slice(&[32, 0]); // bpp
    buf.extend_from_slice(&(image_data_size as u32).to_le_bytes());
    buf.extend_from_slice(&data_offset.to_le_bytes());

    // BMP info header
    buf.extend_from_slice(&40u32.to_le_bytes());
    buf.extend_from_slice(&(w as i32).to_le_bytes());
    buf.extend_from_slice(&((h * 2) as i32).to_le_bytes()); // ICO doubles height
    buf.extend_from_slice(&[1, 0]); // planes
    buf.extend_from_slice(&[32, 0]); // bpp
    buf.extend_from_slice(&[0; 24]); // rest of header (zeroed)

    // pixel data (BGRA, bottom-up)
    for y_row in 0..h {
        let y = h - 1 - y_row; // bottom-up
        for x in 0..w {
            let inside = x > 4 && x < 27 && y > 4 && y < 27;
            let accent = x > 9 && x < 23 && y > 9 && y < 23;
            let (b, g, r, a) = if accent {
                (235u8, 99u8, 37u8, 255u8)
            } else if inside {
                (178u8, 145u8, 8u8, 255u8)
            } else {
                (0u8, 0u8, 0u8, 0u8)
            };
            buf.extend_from_slice(&[b, g, r, a]);
        }
    }

    // AND mask (all zeros for 32-bit with alpha)
    buf.resize(buf.len() + and_mask_size, 0);

    buf
}
