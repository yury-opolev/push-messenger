//! The status of the agents' bridges, read from the database with the drain role.

use chrono::Utc;
use push_audit_svc::status::{BridgeReport, PgBridgeReport};
use push_store::Connector;
use sqlx::{Connection, PgConnection, PgPool};
use uuid::Uuid;

use crate::world::World;

async fn agent(owner: &PgPool, agent: u128, person: u128) {
    for user in [agent, person] {
        sqlx::query(
            "INSERT INTO messaging.known_user (user_id) VALUES ($1) ON CONFLICT DO NOTHING",
        )
        .bind(Uuid::from_u128(user))
        .execute(owner)
        .await
        .unwrap();
    }
    sqlx::query("INSERT INTO messaging.agent_owner (agent_user_id, owner_user_id) VALUES ($1, $2)")
        .bind(Uuid::from_u128(agent))
        .bind(Uuid::from_u128(person))
        .execute(owner)
        .await
        .unwrap();
}

async fn reported(owner: &PgPool, agent: u128, days_ago: i32) {
    sqlx::query(
        "INSERT INTO messaging.audit_agent_client \
         (agent_id, bridge_version, tray_version, backend_name, backend_version, reported_at) \
         VALUES ($1, '1', '', 'coda', '2', now() - make_interval(days => $2))",
    )
    .bind(Uuid::from_u128(agent))
    .bind(days_ago)
    .execute(owner)
    .await
    .unwrap();
}

fn report(world: &World) -> PgBridgeReport {
    PgBridgeReport::new(Connector::from_options(world.drain_options()))
}

#[tokio::test]
async fn the_agents_without_a_recent_report_are_listed_as_without_support() {
    let world = World::new().await;
    agent(&world.owner, 1, 100).await;
    agent(&world.owner, 2, 100).await;
    agent(&world.owner, 3, 100).await;
    reported(&world.owner, 1, 0).await;
    reported(&world.owner, 3, 8).await;

    let status = report(&world).report().await.unwrap();

    assert!(status.tracked);
    let detail = status.detail.unwrap();
    assert_eq!((detail.agents, detail.reporting), (3, 1));
    let silent: Vec<_> = detail.without_support.iter().map(|a| a.agent_id).collect();
    assert_eq!(silent, [Uuid::from_u128(2), Uuid::from_u128(3)]);
    assert!(
        detail.without_support[0].last_report.is_none(),
        "never reported"
    );
    let last = detail.without_support[1]
        .last_report
        .expect("reported eight days ago");
    assert!((Utc::now() - last).num_days() >= 7);
}

#[tokio::test]
async fn the_list_of_silent_agents_stops_at_one_hundred() {
    let world = World::new().await;
    for number in 1..=105u128 {
        agent(&world.owner, number, 1_000).await;
    }

    let detail = report(&world).report().await.unwrap().detail.unwrap();

    assert_eq!((detail.agents, detail.reporting), (105, 0));
    assert_eq!(detail.without_support.len(), 100);
}

#[tokio::test]
async fn the_drain_role_reads_the_reports_and_the_agent_ids_and_no_more() {
    let world = World::new().await;
    agent(&world.owner, 1, 100).await;
    let mut drain = PgConnection::connect_with(&world.drain_options())
        .await
        .unwrap();

    let owners = sqlx::query("SELECT owner_user_id FROM messaging.agent_owner")
        .fetch_all(&mut drain)
        .await;
    let versions = sqlx::query("SELECT bridge_version FROM messaging.audit_agent_client")
        .fetch_all(&mut drain)
        .await;

    assert!(owners.is_err(), "the owner of an agent stays out of reach");
    assert!(versions.is_ok());
}
