//! [`ClientRepo`] on SQLite: the `clients` and `client_sessions` tables.

use rusqlite::{Connection, Row, params};
use uniwrt_core::{MacAddr, NodeId, Timestamp};
use uniwrt_model::client::{ClientRecord, ClientSession};

use super::ClientRepo;
use crate::{
    Error, Result, Store,
    codec::{enum_column, enum_text, json_column, mac_column, timestamp_column},
};

const SESSION_COLUMNS: &str = "mac, started, ended, ended_by, node, port, medium, band, ssid";

impl ClientRepo for Store {
    async fn clients(&self) -> Result<Vec<ClientRecord>> {
        self.read(|conn| {
            Ok(conn
                .prepare_cached(
                    "SELECT mac, alias, hostname, first_seen, last_seen, blocked, wifi FROM clients ORDER BY mac",
                )?
                .query_map([], |row| {
                    Ok(ClientRecord {
                        mac: mac_column(row, 0)?,
                        alias: row.get(1)?,
                        hostname: row.get(2)?,
                        first_seen: timestamp_column(row, 3)?,
                        last_seen: timestamp_column(row, 4)?,
                        blocked: row.get::<_, Option<i64>>(5)?.map(Timestamp::from_unix_ms),
                        wifi: json_column(row, 6)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    async fn save_clients(&self, records: Vec<ClientRecord>) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        self.write(move |conn| {
            for record in &records {
                upsert(conn, record, Choices::None)?;
            }
            Ok(())
        })
        .await
    }

    async fn save_choices(&self, record: ClientRecord) -> Result<()> {
        self.write(move |conn| upsert(conn, &record, Choices::Both))
            .await
    }

    async fn save_client_alias(&self, record: ClientRecord) -> Result<()> {
        self.write(move |conn| upsert(conn, &record, Choices::Alias))
            .await
    }

    async fn save_client_block(&self, record: ClientRecord) -> Result<()> {
        self.write(move |conn| upsert(conn, &record, Choices::Block))
            .await
    }

    async fn restore_client_alias(
        &self,
        mac: MacAddr,
        expected: Option<&str>,
        alias: Option<String>,
    ) -> Result<bool> {
        let expected = expected.map(str::to_owned);
        self.write(move |conn| {
            let changed = match expected.as_deref() {
                Some(expected) => conn
                    .prepare_cached("UPDATE clients SET alias = ?2 WHERE mac = ?1 AND alias = ?3")?
                    .execute(params![mac.to_string(), alias, expected])?,
                None => conn
                    .prepare_cached(
                        "UPDATE clients SET alias = ?2 WHERE mac = ?1 AND alias IS NULL",
                    )?
                    .execute(params![mac.to_string(), alias])?,
            };
            Ok(changed > 0)
        })
        .await
    }

    async fn restore_client_block(
        &self,
        mac: MacAddr,
        expected: Option<Timestamp>,
        blocked: Option<Timestamp>,
    ) -> Result<bool> {
        self.write(move |conn| {
            let blocked = blocked.map(Timestamp::as_unix_ms);
            let changed = match expected {
                Some(expected) => conn
                    .prepare_cached(
                        "UPDATE clients SET blocked = ?2 WHERE mac = ?1 AND blocked = ?3",
                    )?
                    .execute(params![mac.to_string(), blocked, expected.as_unix_ms()])?,
                None => conn
                    .prepare_cached(
                        "UPDATE clients SET blocked = ?2 WHERE mac = ?1 AND blocked IS NULL",
                    )?
                    .execute(params![mac.to_string(), blocked])?,
            };
            Ok(changed > 0)
        })
        .await
    }

    async fn save_sessions(&self, sessions: Vec<ClientSession>) -> Result<()> {
        if sessions.is_empty() {
            return Ok(());
        }
        self.write(move |conn| {
            let mut insert = conn.prepare_cached(&format!(
                "INSERT INTO client_sessions ({SESSION_COLUMNS})
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT (mac, started) DO UPDATE SET
                 ended = excluded.ended, ended_by = excluded.ended_by, node = excluded.node,
                 port = excluded.port, medium = excluded.medium, band = excluded.band,
                 ssid = excluded.ssid"
            ))?;
            for session in &sessions {
                insert.execute(params![
                    session.mac.to_string(),
                    session.start.as_unix_ms(),
                    session.end.map(Timestamp::as_unix_ms),
                    session.ended_by.map(enum_text),
                    session.node.map(NodeId::get),
                    session.port,
                    enum_text(session.medium),
                    session.band.map(enum_text),
                    session.ssid,
                ])?;
            }
            Ok(())
        })
        .await
    }

    async fn client_sessions(&self, mac: MacAddr, since: Timestamp) -> Result<Vec<ClientSession>> {
        self.read(move |conn| {
            Ok(conn
                .prepare_cached(&format!(
                    "SELECT {SESSION_COLUMNS} FROM client_sessions
                     WHERE mac = ?1 AND (ended IS NULL OR ended >= ?2) ORDER BY started"
                ))?
                .query_map(params![mac.to_string(), since.as_unix_ms()], session)?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    async fn latest_sessions(&self) -> Result<Vec<ClientSession>> {
        self.read(|conn| {
            Ok(conn
                .prepare_cached(&format!(
                    "SELECT {SESSION_COLUMNS} FROM client_sessions AS s
                     WHERE started = (SELECT max(started) FROM client_sessions WHERE mac = s.mac)
                     ORDER BY mac"
                ))?
                .query_map([], session)?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    async fn prune_clients(&self, before: Timestamp) -> Result<(usize, usize)> {
        self.write(move |conn| {
            let before = before.as_unix_ms();
            let gone = "SELECT mac FROM clients WHERE alias IS NULL AND blocked IS NULL AND last_seen < ?1";
            let sessions = conn
                .prepare_cached(&format!(
                    "DELETE FROM client_sessions WHERE ended < ?1 OR mac IN ({gone})"
                ))?
                .execute([before])?;
            let clients = conn
                .prepare_cached("DELETE FROM clients WHERE alias IS NULL AND blocked IS NULL AND last_seen < ?1")?
                .execute([before])?;
            Ok((clients, sessions))
        })
        .await
    }
}

/// Which user choices a record save writes over an existing client.
#[derive(Clone, Copy)]
enum Choices {
    None,
    Alias,
    Block,
    Both,
}

/// Saves a record: a new one whole, an existing one's hostname (when known), the earlier first
/// and the later last sighting, its Wi-Fi capabilities (when any), and the user choices
/// `choices` names.
fn upsert(conn: &Connection, record: &ClientRecord, choices: Choices) -> Result<()> {
    let choices = match choices {
        Choices::None => "",
        Choices::Alias => "alias = excluded.alias,",
        Choices::Block => "blocked = excluded.blocked,",
        Choices::Both => "alias = excluded.alias, blocked = excluded.blocked,",
    };
    let wifi = if record.wifi.is_empty() {
        None
    } else {
        Some(
            serde_json::to_string(&record.wifi).map_err(|source| Error::Encode {
                what: "client Wi-Fi capabilities",
                source,
            })?,
        )
    };
    conn.prepare_cached(&format!(
        "INSERT INTO clients (mac, alias, hostname, first_seen, last_seen, blocked, wifi)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT (mac) DO UPDATE SET {choices}
         hostname = coalesce(excluded.hostname, clients.hostname),
         wifi = coalesce(excluded.wifi, clients.wifi),
         first_seen = min(clients.first_seen, excluded.first_seen),
         last_seen = max(clients.last_seen, excluded.last_seen)"
    ))?
    .execute(params![
        record.mac.to_string(),
        record.alias,
        record.hostname,
        record.first_seen.as_unix_ms(),
        record.last_seen.as_unix_ms(),
        record.blocked.map(Timestamp::as_unix_ms),
        wifi,
    ])?;
    Ok(())
}

fn session(row: &Row<'_>) -> rusqlite::Result<ClientSession> {
    Ok(ClientSession {
        mac: mac_column(row, 0)?,
        start: timestamp_column(row, 1)?,
        end: row.get::<_, Option<i64>>(2)?.map(Timestamp::from_unix_ms),
        ended_by: optional_enum(row, 3)?,
        node: row.get::<_, Option<i64>>(4)?.map(NodeId::new),
        port: row.get(5)?,
        medium: enum_column(row, 6)?,
        band: optional_enum(row, 7)?,
        ssid: row.get(8)?,
    })
}

fn optional_enum<T: serde::de::DeserializeOwned>(
    row: &Row<'_>,
    index: usize,
) -> rusqlite::Result<Option<T>> {
    match row.get_ref(index)? {
        rusqlite::types::ValueRef::Null => Ok(None),
        _ => enum_column(row, index).map(Some),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use uniwrt_core::{MacAddr, NodeId, Timestamp};
    use uniwrt_model::{
        client::{ClientMedium, ClientRecord, ClientSession, ClientWifi, SessionEnd},
        facts::StationCapability,
        wifi::{Band, WifiStandard},
    };

    use crate::{ClientRepo as _, testing};

    fn mac(last: u8) -> MacAddr {
        MacAddr::new([0xf0, 0x18, 0x98, 0, 0, last])
    }

    fn ms(ms: i64) -> Timestamp {
        Timestamp::from_unix_ms(ms)
    }

    fn record(last: u8, seen: (i64, i64)) -> ClientRecord {
        ClientRecord {
            mac: mac(last),
            alias: None,
            hostname: Some(format!("host{last}")),
            first_seen: ms(seen.0),
            last_seen: ms(seen.1),
            blocked: None,
            wifi: ClientWifi::default(),
        }
    }

    fn session(last: u8, start: i64, end: Option<i64>) -> ClientSession {
        ClientSession {
            mac: mac(last),
            node: Some(NodeId::new(2)),
            port: Some("phy1-ap0".to_owned()),
            medium: ClientMedium::Wifi,
            band: Some(Band::G5),
            ssid: Some("home".to_owned()),
            start: ms(start),
            end: end.map(ms),
            ended_by: end.map(|_| SessionEnd::Left),
        }
    }

    #[tokio::test]
    async fn records_merge_and_keep_their_alias_and_block() {
        let (_dir, store, _) = testing::open().await;
        store
            .save_clients(vec![record(1, (100, 200))])
            .await
            .unwrap();
        let named = ClientRecord {
            alias: Some("Anna's phone".to_owned()),
            ..record(1, (100, 250))
        };
        store.save_choices(named).await.unwrap();
        // A later save without the alias keeps it, and the widest sightings.
        let later = ClientRecord {
            hostname: None,
            ..record(1, (150, 300))
        };
        store
            .save_clients(vec![later, record(2, (10, 20))])
            .await
            .unwrap();
        let clients = store.clients().await.unwrap();
        assert_eq!(
            clients[0],
            ClientRecord {
                alias: Some("Anna's phone".to_owned()),
                ..record(1, (100, 300))
            }
        );
        assert_eq!(clients[1], record(2, (10, 20)));
        // Wi-Fi capabilities are kept by a later save that has none.
        let wifi = ClientWifi {
            standard: Some(WifiStandard::He),
            bands: [Band::G2, Band::G5].into(),
            capabilities: [StationCapability::FastTransition].into(),
        };
        store
            .save_clients(vec![ClientRecord {
                wifi: wifi.clone(),
                ..record(2, (10, 30))
            }])
            .await
            .unwrap();
        store.save_clients(vec![record(2, (10, 40))]).await.unwrap();
        assert_eq!(
            store.clients().await.unwrap()[1],
            ClientRecord {
                wifi,
                ..record(2, (10, 40))
            }
        );
        let blocked = ClientRecord {
            blocked: Some(ms(400)),
            ..record(1, (100, 300))
        };
        store.save_choices(blocked.clone()).await.unwrap();
        assert_eq!(store.clients().await.unwrap()[0], blocked);
        // Sightings saved later keep the block.
        store
            .save_clients(vec![record(1, (100, 500))])
            .await
            .unwrap();
        assert_eq!(store.clients().await.unwrap()[0].blocked, Some(ms(400)));
        store.save_choices(record(1, (100, 300))).await.unwrap();
        assert_eq!(store.clients().await.unwrap()[0].alias, None);
        assert_eq!(store.clients().await.unwrap()[0].blocked, None);
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn choice_updates_keep_the_other_field_and_roll_back_optimistically() {
        let (dir, store, clock) = testing::open().await;
        let from_store = || async { store.clients().await.unwrap().into_iter().next().unwrap() };
        store
            .save_clients(vec![record(1, (100, 200))])
            .await
            .unwrap();
        // Interleaved rename and block from stale snapshots keep both choices.
        store
            .save_client_alias(ClientRecord {
                alias: Some("new".to_owned()),
                ..record(1, (100, 200))
            })
            .await
            .unwrap();
        store
            .save_client_block(ClientRecord {
                blocked: Some(ms(400)),
                ..record(1, (100, 200))
            })
            .await
            .unwrap();
        let stored = from_store().await;
        assert_eq!(stored.alias.as_deref(), Some("new"));
        assert_eq!(stored.blocked, Some(ms(400)));
        // The other order, and each ignoring the other field, does too.
        store
            .save_client_block(ClientRecord {
                blocked: None,
                alias: Some("stale".to_owned()),
                ..record(1, (100, 200))
            })
            .await
            .unwrap();
        assert_eq!(from_store().await.alias.as_deref(), Some("new"));
        store
            .save_client_alias(ClientRecord {
                alias: Some("newer".to_owned()),
                blocked: Some(ms(999)),
                ..record(1, (100, 200))
            })
            .await
            .unwrap();
        let stored = from_store().await;
        assert_eq!(stored.alias.as_deref(), Some("newer"));
        assert_eq!(stored.blocked, None);

        // Rollbacks only change a field still holding the value the failed request wrote.
        assert!(
            store
                .restore_client_alias(mac(1), Some("newer"), Some("old".to_owned()))
                .await
                .unwrap()
        );
        assert!(
            !store
                .restore_client_alias(mac(1), Some("newer"), Some("old".to_owned()))
                .await
                .unwrap()
        );
        assert_eq!(from_store().await.alias.as_deref(), Some("old"));
        store
            .save_client_block(ClientRecord {
                blocked: Some(ms(400)),
                ..record(1, (100, 200))
            })
            .await
            .unwrap();
        assert!(
            store
                .restore_client_block(mac(1), Some(ms(400)), None)
                .await
                .unwrap()
        );
        assert!(
            !store
                .restore_client_block(mac(1), Some(ms(400)), None)
                .await
                .unwrap()
        );

        // Reopened, the stored choices persist.
        store
            .save_client_alias(ClientRecord {
                alias: Some("kept".to_owned()),
                blocked: Some(ms(700)),
                ..record(1, (100, 200))
            })
            .await
            .unwrap();
        store
            .save_client_block(ClientRecord {
                blocked: Some(ms(700)),
                alias: Some("ignored".to_owned()),
                ..record(1, (100, 200))
            })
            .await
            .unwrap();
        drop(store);
        let reopened = crate::Store::open(dir.path().join("test.db"), Arc::new(clock))
            .await
            .unwrap();
        let stored = reopened
            .clients()
            .await
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        assert_eq!(stored.alias.as_deref(), Some("kept"));
        assert_eq!(stored.blocked, Some(ms(700)));
    }

    #[tokio::test]
    async fn sessions_update_by_start_and_read_back_by_time() {
        let (_dir, store, _) = testing::open().await;
        store
            .save_sessions(vec![session(1, 100, Some(200)), session(1, 300, None)])
            .await
            .unwrap();
        let roamed = ClientSession {
            ended_by: Some(SessionEnd::Roamed),
            ..session(1, 100, Some(200))
        };
        let wired = ClientSession {
            medium: ClientMedium::Wired,
            band: None,
            ssid: None,
            node: None,
            port: None,
            ..session(2, 50, None)
        };
        store
            .save_sessions(vec![roamed.clone(), wired.clone()])
            .await
            .unwrap();
        assert_eq!(
            store.client_sessions(mac(1), ms(0)).await.unwrap(),
            [roamed, session(1, 300, None)]
        );
        assert_eq!(
            store.client_sessions(mac(1), ms(250)).await.unwrap(),
            [session(1, 300, None)]
        );
        assert_eq!(
            store.latest_sessions().await.unwrap(),
            [session(1, 300, None), wired]
        );
    }

    #[tokio::test]
    async fn pruning_forgets_old_sessions_and_unnamed_clients() {
        let (_dir, store, _) = testing::open().await;
        store
            .save_clients(vec![
                record(1, (0, 100)),
                record(2, (0, 100)),
                record(3, (0, 900)),
            ])
            .await
            .unwrap();
        store
            .save_choices(ClientRecord {
                alias: Some("Kept".to_owned()),
                ..record(2, (0, 100))
            })
            .await
            .unwrap();
        // A blocked client is kept too, so its block outlives its absence.
        store
            .save_choices(ClientRecord {
                blocked: Some(ms(50)),
                ..record(4, (0, 100))
            })
            .await
            .unwrap();
        store
            .save_sessions(vec![
                session(1, 0, None),
                session(2, 0, Some(100)),
                session(3, 0, Some(100)),
                session(3, 800, Some(900)),
            ])
            .await
            .unwrap();
        assert_eq!(store.prune_clients(ms(500)).await.unwrap(), (1, 3));
        let left: Vec<_> = store
            .clients()
            .await
            .unwrap()
            .into_iter()
            .map(|client| client.mac)
            .collect();
        assert_eq!(left, [mac(2), mac(3), mac(4)]);
        assert_eq!(
            store.latest_sessions().await.unwrap(),
            [session(3, 800, Some(900))]
        );
    }
}
