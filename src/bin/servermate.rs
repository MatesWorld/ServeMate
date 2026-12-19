//! Compatibility launcher for scripts that still run `servermate`.
use std::{env, io, process::Command};

fn main() -> io::Result<()> {
    let binary =
        env::current_exe()?.with_file_name(format!("servemate{}", env::consts::EXE_SUFFIX));
    let mut command = Command::new(binary);
    command.args(env::args_os().skip(1));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(command.exec())
    }
    #[cfg(not(unix))]
    std::process::exit(command.status()?.code().unwrap_or(1));
}
