use semver::Version;
use std::{env, path::PathBuf, process::ExitCode};
use veyrix_plugin_installer::{HostContext, PluginManager};
use veyrix_plugin_package::{Architecture, TrustKey, decode_hex};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let mut arguments = env::args_os().skip(1);
    let package = PathBuf::from(arguments.next().ok_or("expected package path")?);
    let root = PathBuf::from(arguments.next().ok_or("expected installation root")?);
    let key_id = arguments
        .next()
        .and_then(|value| value.into_string().ok())
        .ok_or("expected trust key id")?;
    let coordinates = arguments
        .next()
        .and_then(|value| value.into_string().ok())
        .ok_or("expected trust key coordinates")?;
    if arguments.next().is_some() {
        return Err("unexpected arguments".into());
    }
    let coordinates = decode_hex::<64>(&coordinates).ok_or("trust key coordinates are invalid")?;
    let manager = PluginManager::new(
        root,
        HostContext {
            version: Version::parse(
                &env::var("VEYRIX_HOST_VERSION").unwrap_or_else(|_| "0.4.0".into()),
            )
            .map_err(|error| error.to_string())?,
            protocol: 1,
            architecture: Architecture::X86_64,
        },
    )
    .map_err(|error| error.to_string())?;
    let installed = manager
        .install_package(
            &package,
            &[TrustKey {
                id: &key_id,
                coordinates,
            }],
            true,
        )
        .map_err(|error| error.to_string())?
        .plugin;
    println!(
        "{}",
        serde_json::json!({
            "id": installed.id,
            "name": installed.name,
            "version": installed.version.to_string(),
            "enabled": installed.enabled,
        })
    );
    Ok(())
}
