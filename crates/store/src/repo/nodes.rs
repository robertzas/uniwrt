//! [`NodeRepo`] on SQLite: the `nodes` table.

use rusqlite::{Connection, OptionalExtension as _, Row, params};
use uniwrt_core::NodeId;
use uniwrt_model::node::{NewNode, Node, NodeMode, NodeRole};

use super::{NodeRepo, adoption};
use crate::{
    Adoption, Result, Store,
    codec::{constraint, enum_column, enum_text, mac_column, timestamp_column},
};

fn node_from_row(row: &Row<'_>) -> rusqlite::Result<Node> {
    Ok(Node {
        id: NodeId::new(row.get(0)?),
        name: row.get(1)?,
        mac: mac_column(row, 2)?,
        board_name: row.get(3)?,
        host: row.get(4)?,
        port: row.get(5)?,
        role: enum_column(row, 6)?,
        mode: enum_column(row, 7)?,
        created_at: timestamp_column(row, 8)?,
        updated_at: timestamp_column(row, 9)?,
    })
}

fn insert(conn: &Connection, node: NewNode, now: i64) -> Result<Node> {
    let NewNode {
        name,
        mac,
        board_name,
        host,
        port,
        role,
    } = node;
    conn.prepare_cached(
        "INSERT INTO nodes (name, mac, board_name, host, port, role, mode, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)
         RETURNING id, name, mac, board_name, host, port, role, mode, created_at, updated_at",
    )?
    .query_row(
        params![
            name,
            mac.to_string(),
            board_name,
            host,
            port,
            enum_text(role),
            enum_text(NodeMode::Observe),
            now,
        ],
        node_from_row,
    )
    .map_err(|err| constraint(err, "node", mac))
}

impl NodeRepo for Store {
    async fn create_node(&self, node: NewNode) -> Result<Node> {
        let now = self.now().as_unix_ms();
        self.write(move |conn| insert(conn, node, now)).await
    }

    async fn adopt_node(&self, adoption: Adoption) -> Result<Node> {
        let now = self.now().as_unix_ms();
        let encoded = adoption.encode()?;
        self.write(move |conn| {
            let node = insert(conn, adoption.node.clone(), now)?;
            adoption::record(conn, node.id, adoption, &encoded)?;
            Ok(node)
        })
        .await
    }

    async fn replace_node(&self, id: NodeId, adoption: Adoption) -> Result<Option<Node>> {
        let now = self.now().as_unix_ms();
        let encoded = adoption.encode()?;
        self.write(move |conn| {
            let NewNode {
                mac,
                board_name,
                host,
                port,
                ..
            } = adoption.node.clone();
            let Some(node) = conn
                .prepare_cached(
                    "UPDATE nodes SET mac = ?2, board_name = ?3, host = ?4, port = ?5, mode = ?6,
                     updated_at = ?7 WHERE id = ?1
                     RETURNING id, name, mac, board_name, host, port, role, mode, created_at, updated_at",
                )?
                .query_row(
                    params![
                        id.get(),
                        mac.to_string(),
                        board_name,
                        host,
                        port,
                        enum_text(NodeMode::Observe),
                        now
                    ],
                    node_from_row,
                )
                .optional()
                .map_err(|err| constraint(err, "node", mac))?
            else {
                return Ok(None);
            };
            // What the controller knew of the old device's configuration and secrets.
            for table in ["node_config", "config_drift", "drift_mutes", "node_applied"] {
                conn.execute(&format!("DELETE FROM {table} WHERE node_id = ?1"), [id.get()])?;
            }
            conn.prepare_cached("DELETE FROM vault WHERE name LIKE ?1")?
                .execute([format!("node/{}/%", id.get())])?;
            conn.prepare_cached("DELETE FROM ztp_approvals WHERE node_id = ?1 OR mac = ?2")?
                .execute(params![id.get(), mac.to_string()])?;
            adoption::take_over(conn, id, adoption, &encoded)?;
            Ok(Some(node))
        })
        .await
    }

    async fn node(&self, id: NodeId) -> Result<Option<Node>> {
        self.read(move |conn| {
            Ok(conn
                .prepare_cached(
                    "SELECT id, name, mac, board_name, host, port, role, mode, created_at, updated_at
                     FROM nodes WHERE id = ?1",
                )?
                .query_row([id.get()], node_from_row)
                .optional()?)
        })
        .await
    }

    async fn nodes(&self) -> Result<Vec<Node>> {
        self.read(|conn| {
            Ok(conn
                .prepare_cached(
                    "SELECT id, name, mac, board_name, host, port, role, mode, created_at, updated_at
                     FROM nodes ORDER BY id",
                )?
                .query_map([], node_from_row)?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    async fn set_node_mode(&self, id: NodeId, mode: NodeMode) -> Result<Option<Node>> {
        let now = self.now().as_unix_ms();
        let observe = mode == NodeMode::Observe;
        let mode = enum_text(mode);
        self.write(move |conn| {
            if observe {
                // Drift is watched on managed nodes only.
                conn.prepare_cached("DELETE FROM node_config WHERE node_id = ?1")?
                    .execute([id.get()])?;
                conn.prepare_cached("DELETE FROM config_drift WHERE node_id = ?1")?
                    .execute([id.get()])?;
            }
            Ok(conn
                .prepare_cached(
                    "UPDATE nodes SET mode = ?2, updated_at = ?3 WHERE id = ?1
                     RETURNING id, name, mac, board_name, host, port, role, mode, created_at, updated_at",
                )?
                .query_row(params![id.get(), mode, now], node_from_row)
                .optional()?)
        })
        .await
    }

    async fn set_node_role(&self, id: NodeId, role: NodeRole) -> Result<Option<Node>> {
        let now = self.now().as_unix_ms();
        let role = enum_text(role);
        self.write(move |conn| {
            Ok(conn
                .prepare_cached(
                    "UPDATE nodes SET role = ?2, updated_at = ?3 WHERE id = ?1
                     RETURNING id, name, mac, board_name, host, port, role, mode, created_at, updated_at",
                )?
                .query_row(params![id.get(), role, now], node_from_row)
                .optional()?)
        })
        .await
    }

    async fn delete_node(&self, id: NodeId) -> Result<bool> {
        let now = self.now().as_unix_ms();
        self.write(move |conn| {
            let raw = id.get();
            // Its own tables follow by their foreign keys; these name it by text.
            let entity = format!("node:{raw}");
            let below = format!("node:{raw}/%");
            super::rf::remove_node_scans(conn, raw, now)?;
            for table in ["metrics_raw", "metrics_1m", "metrics_1h"] {
                conn.execute(
                    &format!(
                        "DELETE FROM {table} WHERE series IN \
                         (SELECT id FROM metric_series WHERE entity = ?1 OR entity LIKE ?2)"
                    ),
                    params![entity, below],
                )?;
            }
            conn.prepare_cached("DELETE FROM metric_series WHERE entity = ?1 OR entity LIKE ?2")?
                .execute(params![entity, below])?;
            conn.prepare_cached("DELETE FROM topology_layout WHERE vertex = ?1")?
                .execute([&entity])?;
            conn.prepare_cached("DELETE FROM vault WHERE name LIKE ?1")?
                .execute([format!("node/{raw}/%")])?;
            conn.prepare_cached(
                "UPDATE settings SET value = json_remove(value, ?2) WHERE key = ?1",
            )?
            .execute(params![
                uniwrt_model::firmware::FirmwareSources::KEY,
                format!("$.nodes.\"{raw}\"")
            ])?;
            Ok(conn
                .prepare_cached("DELETE FROM nodes WHERE id = ?1")?
                .execute([raw])?
                > 0)
        })
        .await
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use uniwrt_core::{MacAddr, NodeId};
    use uniwrt_model::node::{NewNode, NodeMode, NodeRole};

    use rusqlite::params;

    use crate::{Error, NodeRepo as _, Result, testing};

    pub(crate) fn new_node(last_octet: u8) -> NewNode {
        NewNode {
            name: format!("ap{last_octet}"),
            mac: MacAddr::new([0x94, 0x83, 0xc4, 0, 0, last_octet]),
            board_name: "glinet,gl-mt6000".to_owned(),
            host: format!("10.0.0.{last_octet}"),
            port: 22,
            role: NodeRole::Ap,
        }
    }

    #[tokio::test]
    async fn the_role_changes_and_an_unknown_node_is_none() {
        let (_dir, store, clock) = testing::open().await;
        let node = store.create_node(new_node(2)).await.unwrap();
        clock.advance(std::time::Duration::from_secs(1));
        let gateway = store
            .set_node_role(node.id, NodeRole::Gateway)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(gateway.role, NodeRole::Gateway);
        assert!(gateway.updated_at > node.updated_at);
        assert_eq!(store.node(node.id).await.unwrap(), Some(gateway));
        let missing = store
            .set_node_role(NodeId::new(99), NodeRole::Ap)
            .await
            .unwrap();
        assert_eq!(missing, None);
    }

    #[tokio::test]
    async fn the_mode_changes_and_an_unknown_node_is_none() {
        let (_dir, store, clock) = testing::open().await;
        let node = store.create_node(new_node(2)).await.unwrap();
        clock.advance(std::time::Duration::from_secs(1));
        let managed = store
            .set_node_mode(node.id, NodeMode::Managed)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(managed.mode, NodeMode::Managed);
        assert!(managed.updated_at > node.updated_at);
        assert_eq!(store.node(node.id).await.unwrap(), Some(managed));
        let missing = store
            .set_node_mode(NodeId::new(99), NodeMode::Observe)
            .await
            .unwrap();
        assert_eq!(missing, None);
    }

    #[tokio::test]
    async fn created_nodes_start_in_observe_mode_and_read_back() {
        let (_dir, store, clock) = testing::open().await;
        let first = store.create_node(new_node(2)).await.unwrap();
        clock.advance(std::time::Duration::from_secs(1));
        let second = store.create_node(new_node(3)).await.unwrap();

        assert_eq!(first.mode, NodeMode::Observe);
        assert_eq!(
            (first.created_at, first.updated_at),
            (testing::START, testing::START)
        );
        assert_eq!(first.mac, new_node(2).mac);
        assert!(second.id > first.id);
        assert_eq!(store.node(first.id).await.unwrap(), Some(first.clone()));
        assert_eq!(store.nodes().await.unwrap(), [first, second]);
        assert_eq!(store.node(NodeId::new(99)).await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_second_node_with_the_same_mac_conflicts() {
        let (_dir, store, _) = testing::open().await;
        store.create_node(new_node(2)).await.unwrap();
        let mut twin = new_node(2);
        twin.host = "10.0.0.99".to_owned();
        let err = store.create_node(twin).await.unwrap_err();
        assert!(
            matches!(&err, Error::Conflict { what: "node", key } if key == "94:83:c4:00:00:02"),
            "{err:?}"
        );
        assert_eq!(store.nodes().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_deleted_node_takes_what_names_it_by_text_and_nothing_else() {
        let (_dir, store, _) = testing::open().await;
        let gone = store.create_node(new_node(2)).await.unwrap().id;
        let kept = store.create_node(new_node(3)).await.unwrap().id;
        let sources = format!(r#"{{"repo":null,"nodes":{{"{gone}":"asu","{kept}":"official"}}}}"#);
        store
            .write(move |conn| {
                for (id, entity) in [
                    (1, format!("node:{gone}")),
                    (2, format!("node:{gone}/radio:radio0")),
                    (3, format!("node:{kept}")),
                    (4, format!("node:{gone}0")),
                ] {
                    conn.execute(
                        "INSERT INTO metric_series (id, entity, metric) VALUES (?1, ?2, 'cpu')",
                        params![id, entity],
                    )?;
                    conn.execute("INSERT INTO metrics_raw VALUES (?1, 0, 1.0)", [id])?;
                }
                for vertex in [format!("node:{gone}"), format!("node:{kept}")] {
                    conn.execute("INSERT INTO topology_layout VALUES (?1, 0, 0)", [vertex])?;
                }
                for name in [
                    format!("node/{gone}/root_password"),
                    format!("node/{kept}/root_password"),
                ] {
                    conn.execute("INSERT INTO vault VALUES (?1, 'x', x'00', 0, 0)", [name])?;
                }
                conn.execute(
                    "INSERT INTO settings VALUES ('firmware_sources', ?1, 0)",
                    [sources],
                )?;
                Ok(())
            })
            .await
            .unwrap();

        assert!(store.delete_node(gone).await.unwrap());
        let left = store
            .read(|conn| {
                let strings = |sql: &str| -> Result<Vec<String>> {
                    let mut statement = conn.prepare(sql)?;
                    let rows = statement.query_map([], |row| row.get(0))?;
                    Ok(rows.collect::<rusqlite::Result<_>>()?)
                };
                Ok((
                    strings("SELECT entity FROM metric_series ORDER BY id")?,
                    strings("SELECT CAST(series AS TEXT) FROM metrics_raw ORDER BY series")?,
                    strings("SELECT vertex FROM topology_layout")?,
                    strings("SELECT name FROM vault")?,
                    strings("SELECT value FROM settings")?,
                ))
            })
            .await
            .unwrap();
        assert_eq!(left.0, [format!("node:{kept}"), format!("node:{gone}0")]);
        assert_eq!(left.1, ["3", "4"]);
        assert_eq!(left.2, [format!("node:{kept}")]);
        assert_eq!(left.3, [format!("node/{kept}/root_password")]);
        assert_eq!(
            left.4,
            [format!(
                r#"{{"repo":null,"nodes":{{"{kept}":"official"}}}}"#
            )]
        );
        assert_eq!(store.nodes().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn deleted_ids_are_never_reused() {
        let (_dir, store, _) = testing::open().await;
        let first = store.create_node(new_node(2)).await.unwrap();
        assert!(store.delete_node(first.id).await.unwrap());
        assert!(!store.delete_node(first.id).await.unwrap());
        let next = store.create_node(new_node(2)).await.unwrap();
        assert!(next.id > first.id);
    }

    #[tokio::test]
    async fn nodes_survive_reopening() {
        let (dir, store, clock) = testing::open().await;
        let node = store.create_node(new_node(2)).await.unwrap();
        store.close().await;
        let reopened = crate::Store::open(dir.path().join("test.db"), std::sync::Arc::new(clock))
            .await
            .unwrap();
        assert_eq!(reopened.nodes().await.unwrap(), [node]);
    }

    #[tokio::test]
    async fn an_unknown_stored_role_is_a_decode_error() {
        let (_dir, store, _) = testing::open().await;
        let node = store.create_node(new_node(2)).await.unwrap();
        store
            .write(move |conn| {
                conn.execute(
                    "UPDATE nodes SET role = 'router' WHERE id = ?1",
                    [node.id.get()],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let err = store.nodes().await.unwrap_err();
        assert!(
            matches!(
                err,
                Error::Sqlite(rusqlite::Error::FromSqlConversionFailure(6, ..))
            ),
            "{err:?}"
        );
    }
}
