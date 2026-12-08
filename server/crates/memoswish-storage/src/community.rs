//! 同一事务实现分别以 SQLite 和 PostgreSQL 的具体类型编译。
mod privacy;
mod search_match;

use async_trait::async_trait;
use chrono::Utc;
use memoswish_core::{
    AccountPrincipal, CoreError, CoreResult, Permission, Principal, Role,
    community::*,
    ids::{new_id, sha256_hex},
};
use memoswish_protocol::*;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sqlx::{Row, types::Json};

fn db(_: sqlx::Error) -> CoreError {
    CoreError::internal("community persistence failed")
}
fn json(value: &impl Serialize) -> CoreResult<String> {
    serde_json::to_string(value).map_err(CoreError::internal)
}
fn parse<T: DeserializeOwned>(value: &str) -> CoreResult<T> {
    serde_json::from_str(value).map_err(CoreError::internal)
}
fn missing() -> CoreError {
    CoreError::NotFound("community item".into())
}
fn changed() -> CoreError {
    CoreError::Conflict("community version changed".into())
}

// 用具体后端类型编译同一组事务，SQLx 的参数和行解码保留静态检查。
macro_rules! community_backend {
    ($module:ident,$repo:path, $db:ty) => {
        mod $module {
            use super::*;
            type Repo = $repo;
            type Db = $db;
            type Tx<'a> = sqlx::Transaction<'a, Db>;
            mod agent {
                include!("community/agent.rs");
            }
            mod account {
                include!("community/account.rs");
            }
            mod search {
                include!("community/search.rs");
            }
            mod server_speech {
                include!("community/server_speech.rs");
            }
            mod catalog {
                include!("community/catalog.rs");
            }
            mod feed {
                include!("community/feed.rs");
            }
            mod publication {
                include!("community/publication.rs");
            }
            mod moderation {
                include!("community/moderation.rs");
            }
            mod starter {
                include!("community/starter.rs");
            }
        }
    };
}
#[cfg(feature = "sqlite")]
community_backend!(sqlite, crate::sqlite::SqliteRepository, sqlx::Sqlite);
#[cfg(feature = "postgres")]
community_backend!(postgres, crate::postgres::PostgresRepository, sqlx::Postgres);
