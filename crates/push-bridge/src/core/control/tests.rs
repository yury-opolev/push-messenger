//! Commands the backend runs.

use crate::core::tests::{Harness, settle};

#[tokio::test(start_paused = true)]
async fn the_owner_s_task_and_schedule_commands_reach_the_backend() {
    let h = Harness::started().await;
    for (text, command) in [
        ("/tasks", "ListTasks"),
        ("/btw why?", "AskAside"),
        ("/schedule list", "ScheduleList"),
        ("/skills", "Skills"),
        ("/sessions", "ListSessions"),
        ("/effort high", "SetEffort"),
    ] {
        h.messenger.owner_says(text);
        settle().await;
        assert_eq!(h.count(&format!("command {command}")), 1, "{text}");
    }
}
