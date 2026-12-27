//! Installation subprocess adapter for this crate's integration tests. The daemon
//! dispatches its own hidden subcommand to `run_install_child` instead.
fn main() -> std::process::ExitCode {
    agent24_components::run_install_child()
}
