//! `attach`: standard input and output belong to the program that started this one. Nothing
//! else may be written there.

use std::path::Path;

use push_bridge::attach::{self, Server};
use push_bridge::coda::backend::attach::{Attachment, LAST_WORDS};
use push_bridge::computer::Computer;
use push_bridge::config::KeyStorage;

use crate::Failure;

pub async fn serve(dir: &Path, server: &str) -> Result<(), Failure> {
    let result = attached(dir, server).await;
    if let Err(failure) = &result {
        eprintln!("push-agent-bridge: {}", failure.message);
    }
    // A read of standard input cannot be cancelled: a normal return would wait for it.
    std::process::exit(result.map_or_else(|failure| i32::from(failure.code), |()| 0))
}

async fn attached(dir: &Path, server: &str) -> Result<(), Failure> {
    let computer = Computer::new(server, dir, KeyStorage::Windows)
        .map_err(|_| Failure::general("the server's address is not usable"))?;
    let attachment = Attachment::accept(tokio::io::stdin(), tokio::io::stdout())
        .await
        .map_err(|error| Failure::general(error.to_string()))?;
    crate::start_logging(&computer.session_dir(&attachment.hello.session_ref))?;
    let server = Server {
        computer: &computer,
        socket_url: None,
        sign_in_gap: attach::SIGN_IN_GAP,
    };
    let result = attach::serve(&attachment, &server).await;
    let _ = tokio::time::timeout(LAST_WORDS, attachment.closed()).await;
    result.map_err(|refused| Failure::general(format!("attach ended ({})", refused.0)))
}
