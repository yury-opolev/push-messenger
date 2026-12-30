//! The commands that print the one line of JSON that the caller reads.

use std::path::Path;

use push_bridge::computer::{self, Computer, SystemBrowser};
use push_bridge::config::{KeyStorage, OwnAgentTools, computer_name};
use push_bridge::enroll_code::{CodeSource, read_process_code};
use push_bridge::{mode_setting, own_agent_setting, setup};

use crate::Failure;
use crate::cli::{ComputerAction, ComputerCommand, JsonCommand};

pub async fn run(dir: &Path, command: JsonCommand) -> Result<(), Failure> {
    match command {
        JsonCommand::Setup => setup(dir).await,
        JsonCommand::SetMode => set_mode(dir),
        JsonCommand::SetOwnAgentTools => set_own_agent_tools(dir),
        JsonCommand::Computer(command) => computer(dir, command).await,
    }
}

async fn computer(dir: &Path, command: ComputerCommand) -> Result<(), Failure> {
    let result = change_computer(dir, command).await;
    println!("{}", computer::answer(&result));
    result
        .map(drop)
        .map_err(|_| Failure::general("computer failed"))
}

async fn change_computer(
    dir: &Path,
    command: ComputerCommand,
) -> Result<serde_json::Value, computer::Problem> {
    let computer = Computer::new(&command.server, dir, KeyStorage::Windows)?;
    match command.action {
        ComputerAction::Status => computer.status(),
        ComputerAction::Disconnect { with_key } => computer.disconnect(with_key).await,
        ComputerAction::Connect { name, with_code } => {
            let name = name.unwrap_or_else(computer_name);
            if !with_code {
                return computer.connect(&name, &SystemBrowser::default()).await;
            }
            let code = read_process_code(&CodeSource::StandardInput)
                .map_err(|_| computer::Problem::CodeRefused)?;
            computer.connect_with_code(&name, &code).await
        }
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
