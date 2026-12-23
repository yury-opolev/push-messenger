//! The commands that read one JSON object and print the one line of JSON the caller reads.

use std::path::Path;

use push_bridge::{mode_setting, setup};

use crate::Failure;

pub async fn setup(dir: &Path) -> Result<(), Failure> {
    let result = setup::run_process(dir).await;
    println!("{}", setup::answer(&result));
    result
        .map(drop)
        .map_err(|_| Failure::general("setup failed"))
}

pub fn set_mode(dir: &Path) -> Result<(), Failure> {
    let result = mode_setting::run(dir, &mut std::io::stdin().lock());
    println!("{}", mode_setting::answer(result));
    result.map_err(|_| Failure::general("set-mode failed"))
}
