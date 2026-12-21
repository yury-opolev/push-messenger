//! The sink writer's archive and drain, against stores in memory and PostgreSQL.

mod archive;
mod capacity;
mod common;
mod drain;
mod fail_closed;
mod faulty;
mod notes;
mod outage_loop;
mod reconcile;
mod recovery;
mod run_loop;
mod sink_state;
mod world;
