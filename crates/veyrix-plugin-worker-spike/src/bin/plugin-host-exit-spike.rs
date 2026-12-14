use std::{
    env, fs,
    process::{Command, Stdio},
};

fn main() -> std::io::Result<()> {
    let args = env::args_os().skip(1).collect::<Vec<_>>();
    if args.len() != 4 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "expected worker, heartbeat, pid and stop paths",
        ));
    }
    let child = Command::new(&args[0])
        .arg("--heartbeat")
        .arg(&args[1])
        .arg(&args[3])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    fs::write(&args[2], format!("{}\n", child.id()))?;
    Ok(())
}
