//! Local console operations on human identities. The server owns the site and database.
use super::db::FedDb;
use super::types::{Address, new_uuid_v4};
use anyhow::{Result, bail, ensure};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::Row;
use std::collections::HashSet;
use std::str::FromStr;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisteredAdminCandidate {
    pub id: String,
    pub address: String,
    pub display_name: String,
    pub issuer: String,
    pub subject: String,
    pub is_admin: bool,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Person {
    #[serde(flatten)]
    pub account: RegisteredAdminCandidate,
    pub name: String,
    pub archived: bool,
    pub retired: bool,
    pub last_seen_at: Option<i64>,
    pub created_at: i64,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct PersonList {
    pub site_id: String,
    pub users: Vec<Person>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Login {
    pub issuer: String,
    pub subject: String,
    pub name: String,
    pub display_name: String,
    pub admin: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum PersonUpdate {
    Login(Login),
    Admin {
        previous: HashSet<String>,
        selected: HashSet<String>,
    },
    Archive {
        user: String,
    },
    Unarchive {
        user: String,
    },
    Delete {
        user: String,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum PersonChange {
    Login {
        site_id: String,
        name: String,
        created: bool,
        #[serde(flatten)]
        account: RegisteredAdminCandidate,
    },
    Admin {
        site_id: String,
        admins: Vec<String>,
    },
    Archive {
        id: String,
        address: String,
        archived: bool,
    },
    Delete {
        id: String,
        address: String,
        deleted: bool,
    },
}

pub(crate) async fn list(db: &FedDb, site_id: &str, all: bool) -> Result<PersonList> {
    let rows = sqlx::query(
        "SELECT id, name, display_name, address, issuer, subject, is_admin, archived, retired, last_seen_at, created_at
         FROM users WHERE site_id = $1 AND ($2 OR (archived = 0 AND retired = 0))
         ORDER BY created_at ASC"
    ).bind(site_id).bind(all).fetch_all(db.pool()).await?;
    let users = rows
        .into_iter()
        .map(|row| Person {
            account: RegisteredAdminCandidate {
                id: row.get("id"),
                address: row.get("address"),
                display_name: row.get("display_name"),
                issuer: row.get("issuer"),
                subject: row.get("subject"),
                is_admin: row.get("is_admin"),
            },
            name: row.get("name"),
            archived: row.get("archived"),
            retired: row.get("retired"),
            last_seen_at: row.get("last_seen_at"),
            created_at: row.get("created_at"),
        })
        .collect();
    Ok(PersonList {
        site_id: site_id.to_owned(),
        users,
    })
}

pub(crate) async fn update(
    db: &FedDb,
    site_id: &str,
    action: PersonUpdate,
) -> Result<PersonChange> {
    match action {
        PersonUpdate::Login(login) => save_login(db, site_id, login, false).await,
        PersonUpdate::Admin { previous, selected } => {
            let admins = apply_selected_admins(db, site_id, &previous, &selected).await?;
            Ok(PersonChange::Admin {
                site_id: site_id.to_owned(),
                admins,
            })
        }
        PersonUpdate::Archive { user } => archive(db, site_id, user).await,
        PersonUpdate::Unarchive { user } => unarchive(db, site_id, user).await,
        PersonUpdate::Delete { user } => delete(db, site_id, user).await,
    }
}

pub(crate) fn sanitize_local_name(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    let local: String = trimmed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_owned();
    if local.is_empty() || local.len() > 128 {
        bail!("Invalid handle '{raw}'; expected 1..=128 ASCII [A-Za-z0-9._-].");
    }
    if local.eq_ignore_ascii_case("deleted") {
        bail!("Handle 'deleted' is reserved.");
    }
    Ok(local)
}

pub(crate) fn validate_identity_field(label: &str, raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("{label} must not be empty");
    }
    if trimmed.chars().any(|c| c.is_control()) {
        bail!("{label} must not contain control characters");
    }
    Ok(trimmed.to_owned())
}

fn matches_user_query(
    address: &str,
    name: &str,
    display_name: &str,
    issuer: &str,
    subject: &str,
    query: &str,
) -> bool {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return false;
    }
    if let Some(spec) = trimmed.strip_prefix("oidc:") {
        return spec
            .split_once('|')
            .is_some_and(|(i, s)| i.trim() == issuer && s.trim() == subject);
    }
    if address.eq_ignore_ascii_case(trimmed)
        || subject == trimmed
        || name.eq_ignore_ascii_case(trimmed)
        || display_name.eq_ignore_ascii_case(trimmed)
    {
        return true;
    }
    if let Ok(addr) = Address::from_str(address) {
        return addr.matches_acl_pattern(trimmed)
            || addr.short_name().eq_ignore_ascii_case(trimmed)
            || format!("{}@{}", addr.short_name(), addr.site).eq_ignore_ascii_case(trimmed);
    }
    false
}

async fn bump_policy_version_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    site_id: &str,
) -> Result<()> {
    let now_ms = Utc::now().timestamp_millis();
    sqlx::query(
        "UPDATE worker_policy_states
         SET permission_policy_version = permission_policy_version + 1,
             permission_updated_at = $2
         WHERE site_id = $1",
    )
    .bind(site_id)
    .bind(now_ms)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(crate) async fn bootstrap(
    database_url: &str,
    site_id: &str,
    mut login: Login,
) -> Result<PersonChange> {
    ensure!(
        !database_url.contains(":memory:"),
        "Bootstrap requires persistent storage"
    );
    let db = FedDb::open(database_url).await?;
    login.admin = true;
    save_login(&db, site_id, login, true).await
}

async fn save_login(
    db: &FedDb,
    site_id: &str,
    input: Login,
    bootstrap: bool,
) -> Result<PersonChange> {
    let issuer = validate_identity_field("issuer", &input.issuer)?;
    let subject = validate_identity_field("subject", &input.subject)?;
    let mut local_name = sanitize_local_name(&input.name)?;
    let display_name = validate_identity_field("display name", &input.display_name)?;
    let grant_admin = input.admin;
    let mut tx = db.begin_write().await?;
    if bootstrap {
        let used: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM site_config WHERE site_id != $1)
                 OR EXISTS(SELECT 1 FROM users WHERE site_id != $1 OR is_admin = 1)",
        )
        .bind(site_id)
        .fetch_one(&mut *tx)
        .await?;
        ensure!(
            !used,
            "Cannot bootstrap a database for another site or a site that already has an administrator"
        );
    }
    let existing = sqlx::query(
        "SELECT id, address, archived, retired, is_admin, name
         FROM users WHERE site_id = $1 AND issuer = $2 AND subject = $3",
    )
    .bind(site_id)
    .bind(&issuer)
    .bind(&subject)
    .fetch_optional(&mut *tx)
    .await?;

    let (user_id, address, is_admin, created) = if let Some(row) = existing {
        let id: String = row.get(0);
        let addr: String = row.get(1);
        let archived = row.get::<i64, _>(2) != 0;
        let retired = row.get::<i64, _>(3) != 0;
        let prev_admin = row.get::<i64, _>(4) != 0;
        local_name = row.get("name");
        if retired {
            bail!("Account '{addr}' is permanently deleted/retired.");
        }
        if archived {
            bail!("Account '{addr}' is archived; run `chobits person unarchive` first.");
        }
        let next_admin = prev_admin || grant_admin;
        sqlx::query(
            "UPDATE users SET display_name = $4, is_admin = $5
             WHERE site_id = $1 AND issuer = $2 AND subject = $3",
        )
        .bind(site_id)
        .bind(&issuer)
        .bind(&subject)
        .bind(&display_name)
        .bind(if next_admin { 1i64 } else { 0i64 })
        .execute(&mut *tx)
        .await?;
        if next_admin != prev_admin {
            bump_policy_version_tx(&mut tx, site_id).await?;
        }
        (id, addr, next_admin, false)
    } else {
        // Case-insensitive uniqueness across users and agents on this site.
        let taken_user: Option<String> = sqlx::query_scalar(
            "SELECT address FROM users WHERE site_id = $1 AND lower(name) = lower($2) LIMIT 1",
        )
        .bind(site_id)
        .bind(&local_name)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(addr) = taken_user {
            bail!("Handle '{local_name}' is already taken by user '{addr}' on site '{site_id}'");
        }
        let taken_agent: Option<String> = sqlx::query_scalar(
            "SELECT address FROM agents WHERE site_id = $1 AND lower(name) = lower($2) LIMIT 1",
        )
        .bind(site_id)
        .bind(&local_name)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(addr) = taken_agent {
            bail!("Handle '{local_name}' is already taken by agent '{addr}' on site '{site_id}'");
        }

        let uid = new_uuid_v4();
        let addr = Address::with_id(&local_name, &uid, site_id)
            .map_err(|e| anyhow::anyhow!("Invalid address: {e}"))?;
        let id_str = uid.hyphenated().to_string();
        let canonical = addr.as_canonical();
        sqlx::query(
            "INSERT INTO users (id, site_id, issuer, subject, name, address, display_name, is_admin)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(&id_str)
        .bind(site_id)
        .bind(&issuer)
        .bind(&subject)
        .bind(addr.short_name())
        .bind(&canonical)
        .bind(&display_name)
        .bind(if grant_admin { 1i64 } else { 0i64 })
        .execute(&mut *tx)
        .await?;
        if grant_admin {
            bump_policy_version_tx(&mut tx, site_id).await?;
        }
        (id_str, canonical, grant_admin, true)
    };
    tx.commit().await?;

    Ok(PersonChange::Login {
        site_id: site_id.to_owned(),
        name: local_name,
        created,
        account: RegisteredAdminCandidate {
            id: user_id,
            address,
            display_name,
            issuer,
            subject,
            is_admin,
        },
    })
}

async fn find_unique_user_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    site_id: &str,
    query: &str,
    filter_sql: &str,
    state_desc: &str,
) -> Result<(String, String)> {
    let sql = format!(
        "SELECT id, address, name, display_name, issuer, subject
         FROM users WHERE site_id = $1 AND {filter_sql}"
    );
    let rows = sqlx::query(&sql).bind(site_id).fetch_all(&mut **tx).await?;
    let matches: Vec<(String, String)> = rows
        .into_iter()
        .filter(|r| {
            matches_user_query(
                r.get::<&str, _>(1),
                r.get::<&str, _>(2),
                r.get::<&str, _>(3),
                r.get::<&str, _>(4),
                r.get::<&str, _>(5),
                query,
            )
        })
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    match matches.len() {
        0 => bail!("No {state_desc} user matches '{query}' on site '{site_id}'"),
        1 => Ok(matches.into_iter().next().unwrap()),
        n => bail!(
            "Query '{query}' is ambiguous ({n} {state_desc} users matched); use full address or oidc:<issuer>|<subject>"
        ),
    }
}

async fn archive(db: &FedDb, site_id: &str, user: String) -> Result<PersonChange> {
    let mut tx = db.begin_write().await?;
    let (id, address) = find_unique_user_tx(
        &mut tx,
        site_id,
        &user,
        "archived = 0 AND retired = 0",
        "active",
    )
    .await?;
    let now = Utc::now().to_rfc3339();
    sqlx::query(
        "UPDATE users SET archived = 1, archived_at = $3, archived_by = 'console', is_admin = 0
         WHERE site_id = $1 AND id = $2",
    )
    .bind(site_id)
    .bind(&id)
    .bind(&now)
    .execute(&mut *tx)
    .await?;
    bump_policy_version_tx(&mut tx, site_id).await?;
    tx.commit().await?;

    Ok(PersonChange::Archive {
        id,
        address,
        archived: true,
    })
}

async fn unarchive(db: &FedDb, site_id: &str, user: String) -> Result<PersonChange> {
    let mut tx = db.begin_write().await?;
    let (id, address) = find_unique_user_tx(
        &mut tx,
        site_id,
        &user,
        "archived = 1 AND retired = 0",
        "archived (non-deleted)",
    )
    .await?;
    sqlx::query(
        "UPDATE users SET archived = 0, archived_at = NULL, archived_by = NULL
         WHERE site_id = $1 AND id = $2",
    )
    .bind(site_id)
    .bind(&id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    Ok(PersonChange::Archive {
        id,
        address,
        archived: false,
    })
}

async fn delete(db: &FedDb, site_id: &str, user: String) -> Result<PersonChange> {
    let mut tx = db.begin_write().await?;
    let (id, address) =
        find_unique_user_tx(&mut tx, site_id, &user, "retired = 0", "non-deleted").await?;
    let now = Utc::now().to_rfc3339();
    sqlx::query(
        "UPDATE users
         SET archived = 1,
             retired = 1,
             is_admin = 0,
             archived_at = COALESCE(archived_at, $3),
             archived_by = COALESCE(archived_by, 'console')
         WHERE site_id = $1 AND id = $2",
    )
    .bind(site_id)
    .bind(&id)
    .bind(&now)
    .execute(&mut *tx)
    .await?;
    bump_policy_version_tx(&mut tx, site_id).await?;
    tx.commit().await?;

    Ok(PersonChange::Delete {
        id,
        address,
        deleted: true,
    })
}

async fn apply_selected_admins(
    db: &FedDb,
    site_id: &str,
    previous: &HashSet<String>,
    selected_ids: &HashSet<String>,
) -> Result<Vec<String>> {
    let mut tx = db.begin_write().await?;
    let rows = sqlx::query(
        "SELECT id, address, is_admin FROM users WHERE site_id = $1 AND archived = 0 AND retired = 0 ORDER BY created_at ASC",
    )
    .bind(site_id)
    .fetch_all(&mut *tx)
    .await?;

    let current: HashSet<String> = rows
        .iter()
        .filter(|r| r.get::<bool, _>("is_admin"))
        .map(|r| r.get("id"))
        .collect();
    ensure!(
        &current == previous,
        "Site administrators changed. Refresh the selection and try again."
    );
    let mut active_admin_addrs = Vec::new();
    for r in rows {
        let id: String = r.get(0);
        let address: String = r.get(1);
        let flag = if selected_ids.contains(&id) {
            active_admin_addrs.push(address);
            1i64
        } else {
            0i64
        };
        sqlx::query("UPDATE users SET is_admin = $3 WHERE site_id = $1 AND id = $2")
            .bind(site_id)
            .bind(&id)
            .bind(flag)
            .execute(&mut *tx)
            .await?;
    }

    ensure!(
        selected_ids.len() == active_admin_addrs.len(),
        "Selected accounts changed. Refresh the selection and try again."
    );
    bump_policy_version_tx(&mut tx, site_id).await?;
    tx.commit().await?;
    Ok(active_admin_addrs)
}
