use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/brand/icon.ico");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let icon_path = manifest_dir.join("assets").join("brand").join("icon.ico");
    if !icon_path.exists() {
        panic!("缺少品牌图标文件：{}", icon_path.display());
    }

    let major: u16 = env::var("CARGO_PKG_VERSION_MAJOR")
        .expect("CARGO_PKG_VERSION_MAJOR")
        .parse()
        .expect("valid major version");
    let minor: u16 = env::var("CARGO_PKG_VERSION_MINOR")
        .expect("CARGO_PKG_VERSION_MINOR")
        .parse()
        .expect("valid minor version");
    let patch: u16 = env::var("CARGO_PKG_VERSION_PATCH")
        .expect("CARGO_PKG_VERSION_PATCH")
        .parse()
        .expect("valid patch version");
    let pkg_version = env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION");
    let file_version_str = format!("{major}.{minor}.{patch}.0");
    let escaped_icon = icon_path.to_string_lossy().replace('\\', "\\\\");

    let rc_content = format!(
        r#"1 ICON "{escaped_icon}"

1 VERSIONINFO
FILEVERSION {major},{minor},{patch},0
PRODUCTVERSION {major},{minor},{patch},0
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904B0"
        BEGIN
            VALUE "CompanyName", "Veyrix"
            VALUE "FileDescription", "Veyrix - Quietly resilient."
            VALUE "FileVersion", "{file_version_str}"
            VALUE "InternalName", "veyrix"
            VALUE "LegalCopyright", "Copyright (c) 2026 yuwen"
            VALUE "OriginalFilename", "veyrix.exe"
            VALUE "ProductName", "Veyrix"
            VALUE "ProductVersion", "{pkg_version}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 1200
    END
END
"#
    );

    let rc_path = out_dir.join("veyrix.rc");
    fs::write(&rc_path, rc_content).expect("write veyrix.rc");

    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_env == "gnu" {
        println!("cargo:rerun-if-env-changed=WINDRES");
        println!("cargo:rustc-link-arg=-Wl,--no-insert-timestamp");
        let obj_path = out_dir.join("veyrix_res.o");
        let windres = env::var("WINDRES").unwrap_or_else(|_| "windres".to_string());
        let status = Command::new(&windres)
            .arg("-i")
            .arg(&rc_path)
            .arg("-o")
            .arg(&obj_path)
            .arg("-O")
            .arg("coff")
            .status()
            .unwrap_or_else(|e| panic!("调用 {windres} 失败（需要 GNU binutils windres）：{e}"));
        if !status.success() {
            panic!("{windres} 编译 Windows 资源失败，退出码：{status}");
        }
        println!("cargo:rustc-link-arg={}", obj_path.display());
    } else if target_env == "msvc" {
        println!("cargo:rerun-if-env-changed=RC");
        println!("cargo:rustc-link-arg=/Brepro");
        let res_path = out_dir.join("veyrix.res");
        let rc_bin = env::var("RC").unwrap_or_else(|_| "rc.exe".to_string());
        let status = Command::new(&rc_bin)
            .arg("/fo")
            .arg(&res_path)
            .arg(&rc_path)
            .status()
            .unwrap_or_else(|e| panic!("调用 {rc_bin} 失败（需要 Windows SDK rc.exe）：{e}"));
        if !status.success() {
            panic!("{rc_bin} 编译 Windows 资源失败，退出码：{status}");
        }
        println!("cargo:rustc-link-arg={}", res_path.display());
    }
}
