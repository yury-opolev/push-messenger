//! The commands that read one JSON object and print the one line of JSON the caller reads.

use std::path::Path;

use push_bridge::config::OwnAgentTools;
use push_bridge::{mode_setting, own_agent_setting, setup};

use crate::Failure;
use crate::cli::JsonCommand;

pub async fn run(dir: &Path, command: JsonCommand) -> Result<(), Failure> {
    match command {
        JsonCommand::Setup => setup(dir).await,
        JsonCommand::SetMode => set_mode(dir),
        JsonCommand::SetOwnAgentTools => set_own_agent_tools(dir),
    }
}

async fn setup(dir: &Path) -> Result<(), Failure> {
    let result = setup::run_process(dir).await;
    println!("{}", setup::answer(&result));
    result
        .map(drop)
        .map_err(|_| Failure::general("setup failed"))
}

fn set_mode(dir: &Path) -> Result<(), Failure> {
    let result = mode_setting::run(dir, &mut std::io::stdin().lock());
    println!("{}", mode_setting::answer(result));
    result.map_err(|_| Failure::general("set-mode failed"))
}

/// The warning goes to standard error, so that the caller still reads one line of JSON.
fn set_own_agent_tools(dir: &Path) -> Result<(), Failure> {
    let result = own_agent_setting::run(dir, &mut std::io::stdin().lock());
    println!("{}", mode_setting::answer(result.map(drop)));
    let setting = result.map_err(|_| Failure::general("set-own-agent-tools failed"))?;
    if setting == OwnAgentTools::Session {
        eprintln!("{}", own_agent_setting::WARNING);
    }
    Ok(())
}
