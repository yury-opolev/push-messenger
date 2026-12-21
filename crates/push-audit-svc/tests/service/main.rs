//! The sink writer's archive and drain, against stores in memory and PostgreSQL.

mod archive;
mod capacity;
mod common;
mod drain;
mod fail_closed;
mod faulty;
mod minio;
mod notes;
mod outage_loop;
mod quarantine;
mod reconcile;
mod recovery;
mod retained;
mod run_loop;
mod s3_store;
mod sink_state;
mod streaming;
mod world;
