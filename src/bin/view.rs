//! Parse the listen address, then run the view service.
use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    ftm_snake::primary_backup::server::execute().await
}
