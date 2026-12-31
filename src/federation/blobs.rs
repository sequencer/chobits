//! Core peer authorization and attachment metadata.
use crate::federation::types::{Address, FedResult, SignedThreadOp};
pub use chobits_protocol::blobs::*;
use sqlx::{Row, SqlitePool};
use std::str::FromStr;

pub(super) const STUDIO_UPLOAD: &str = "studio_upload";
pub(super) const UPLOAD_BYTES: &str = "upload_bytes";

/// Locally present Studio uploads retained by this user's stages or posts.
/// Return each digest and byte length once, even across multiple grants.
pub async fn user_blob_usage(
    pool: &SqlitePool,
    site_id: &str,
    user_id: &str,
) -> FedResult<Vec<(String, i64)>> {
    Ok(sqlx::query_as(
        "SELECT DISTINCT e.resource_id, b.size_bytes
         FROM user_resource_events e
         JOIN users u ON u.site_id = e.site_id AND u.id = e.user_id
         JOIN blobs b ON b.site_id = e.site_id AND b.sha256 = e.resource_id
         WHERE e.site_id = $1 AND e.user_id = $2 AND e.source_type = $3 AND e.metric = $4
         AND (
             EXISTS (
                 SELECT 1 FROM blob_stages s
                 WHERE s.site_id = e.site_id AND s.sha256 = e.resource_id
                   AND lower(s.actor_address) = lower(u.address)
                   AND (COALESCE(s.staged_at, s.created_at) + $5 > $6
                        OR EXISTS (SELECT 1 FROM draft_blob_stages d WHERE d.id = s.id))
             )
             OR EXISTS (
                 SELECT 1 FROM blob_post_refs r
                 JOIN thread_posts p ON p.site_id = r.site_id AND p.home_site = r.home_site
                     AND p.thread_id = r.thread_id AND p.seq = r.post_seq
                 WHERE r.site_id = e.site_id AND r.sha256 = e.resource_id
                   AND lower(p.author) = lower(u.address)
             )
         )",
    )
    .bind(site_id)
    .bind(user_id)
    .bind(STUDIO_UPLOAD)
    .bind(UPLOAD_BYTES)
    .bind(BLOB_STAGE_TTL_MS)
    .bind(chrono::Utc::now().timestamp_millis())
    .fetch_all(pool)
    .await?)
}

/// Renewal duration (5 minutes) applied to an authorized expired `blob_transfer_grants` row.
const BLOB_TRANSFER_GRANT_RENEWAL_MS: i64 = 300_000;

/// Compute byte ranges of Markdown fenced code blocks (```` ``` ```` / `~~~`) and inline code spans (`` `...` ``).
pub fn markdown_code_ranges(text: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let bytes = text.as_bytes();
    let mut pos = 0usize;
    let mut fence_char: Option<u8> = None;
    let mut fence_len: usize = 0;
    let mut fence_start: usize = 0;

    // First pass: fenced code blocks line by line.
    while pos < bytes.len() {
        let line_start = pos;
        let line_end = bytes[pos..]
            .iter()
            .position(|&b| b == b'\n')
            .map(|rel| pos + rel + 1)
            .unwrap_or(bytes.len());
        let line = &text[line_start..line_end];
        let line_no_nl = line.trim_end_matches(['\r', '\n']);

        let mut spaces = 0usize;
        while spaces < 3 && line_no_nl.as_bytes().get(spaces) == Some(&b' ') {
            spaces += 1;
        }
        let after_indent = &line_no_nl.as_bytes()[spaces..];

        if let Some(fc) = fence_char {
            // Check for closing fence: >= fence_len of fc followed only by spaces/tabs.
            let count = after_indent.iter().take_while(|&&b| b == fc).count();
            if count >= fence_len
                && after_indent[count..]
                    .iter()
                    .all(|&b| matches!(b, b' ' | b'\t'))
            {
                ranges.push((fence_start, line_end));
                fence_char = None;
                fence_len = 0;
            }
        } else if let Some(&first) = after_indent.first()
            && matches!(first, b'`' | b'~')
        {
            let count = after_indent.iter().take_while(|&&b| b == first).count();
            if count >= 3 {
                let info = &after_indent[count..];
                let valid_info = first != b'`' || !info.contains(&b'`');
                if valid_info {
                    fence_char = Some(first);
                    fence_len = count;
                    fence_start = line_start;
                }
            }
        }
        pos = line_end;
    }
    if fence_char.is_some() {
        ranges.push((fence_start, bytes.len()));
    }

    // Second pass: inline code spans outside fenced code blocks.
    let mut idx = 0usize;
    let mut fence_idx = 0usize;
    while idx < bytes.len() {
        while fence_idx < ranges.len() && idx >= ranges[fence_idx].1 {
            fence_idx += 1;
        }
        if fence_idx < ranges.len() && idx >= ranges[fence_idx].0 {
            idx = ranges[fence_idx].1;
            continue;
        }
        if bytes[idx] == b'`' {
            let run_start = idx;
            while idx < bytes.len() && bytes[idx] == b'`' {
                idx += 1;
            }
            let open_len = idx - run_start;
            let limit = if fence_idx < ranges.len() {
                ranges[fence_idx].0
            } else {
                bytes.len()
            };
            let mut search = idx;
            let mut closed_end = None;
            while search < limit {
                if bytes[search] == b'`' {
                    let close_start = search;
                    while search < limit && bytes[search] == b'`' {
                        search += 1;
                    }
                    if search - close_start == open_len {
                        closed_end = Some(search);
                        break;
                    }
                } else {
                    search += 1;
                }
            }
            if let Some(end_pos) = closed_end {
                ranges.push((run_start, end_pos));
                idx = end_pos;
            }
        } else {
            idx += 1;
        }
    }

    ranges.sort_by_key(|r| r.0);
    ranges
}

/// Verify that `sha256` exists in `blobs` AND is authorized for `peer_site` via either:
/// 1. An active operation-scoped `blob_transfer_grants` row (unexpired), OR
/// 2. A published `blob_post_refs` row for a thread where `peer_site` currently has an active member.
pub async fn is_blob_authorized_for_peer(
    pool: &SqlitePool,
    site_id: &str,
    peer_site: &str,
    sha256: &str,
) -> FedResult<bool> {
    let normalized = sha256.trim().to_ascii_lowercase();
    let _ = validate_digest(&normalized)?;

    let committed: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM blobs WHERE site_id = $1 AND sha256 = $2")
            .bind(site_id)
            .bind(&normalized)
            .fetch_one(pool)
            .await?;
    if committed == 0 {
        return Ok(false);
    }

    let now_ms = chrono::Utc::now().timestamp_millis();
    // 1. Check active pending transfer grant scoped to (peer_site, sha256)
    let granted: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM blob_transfer_grants
         WHERE site_id = $1 AND peer_site_id = $2 AND sha256 = $3 AND expires_at > $4",
    )
    .bind(site_id)
    .bind(peer_site)
    .bind(&normalized)
    .bind(now_ms)
    .fetch_one(pool)
    .await?;
    if granted > 0 {
        return Ok(true);
    }

    // 2. Check published post references for any thread with an active member at `peer_site`
    let member_ref: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM blob_post_refs r
         JOIN thread_memberships m
           ON m.site_id = r.site_id AND m.home_site = r.home_site AND m.thread_id = r.thread_id
         WHERE r.site_id = $1 AND r.sha256 = $2
           AND m.member_site = $3 AND m.active = 1",
    )
    .bind(site_id)
    .bind(&normalized)
    .bind(peer_site)
    .fetch_one(pool)
    .await?;

    Ok(member_ref > 0)
}

/// Strictly thread- and operation-scoped peer blob authorization check (Finding 21, `server-spec.md` §4.4).
///
/// When `operation_id` is supplied and matches an expired `blob_transfer_grants` row, renews
/// the grant if and only if `peer_site == home_site`, the originating submission/outbox/hold
/// operation is still pending, and the submitting author still holds active thread membership.
pub async fn is_blob_authorized_for_peer_in_thread(
    pool: &SqlitePool,
    site_id: &str,
    peer_site: &str,
    home_site: &str,
    thread_id: &str,
    operation_id: Option<&str>,
    sha256: &str,
) -> FedResult<bool> {
    let normalized = sha256.trim().to_ascii_lowercase();
    if normalized.len() != 64 || !normalized.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(false);
    }
    let now_ms = chrono::Utc::now().timestamp_millis();

    // 1. Check operation-scoped transfer grant when `operation_id` is supplied.
    if let Some(op_id) = operation_id {
        let max_expires_at: Option<i64> = sqlx::query_scalar(
            "SELECT MAX(expires_at) FROM blob_transfer_grants
             WHERE site_id = $1 AND peer_site_id = $2 AND home_site = $3 AND thread_id = $4
               AND operation_id = $5 AND sha256 = $6",
        )
        .bind(site_id)
        .bind(peer_site)
        .bind(home_site)
        .bind(thread_id)
        .bind(op_id)
        .bind(&normalized)
        .fetch_one(pool)
        .await?;

        if let Some(expires_at) = max_expires_at {
            if expires_at > now_ms {
                return Ok(true);
            }
            // Expired grant: verify originating pending operation and live membership before renewing.
            return try_renew_expired_transfer_grant(
                pool,
                site_id,
                peer_site,
                home_site,
                thread_id,
                op_id,
                &normalized,
                now_ms,
            )
            .await;
        }
    } else {
        let granted: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM blob_transfer_grants
             WHERE site_id = $1 AND peer_site_id = $2 AND home_site = $3 AND thread_id = $4
               AND sha256 = $5 AND expires_at > $6",
        )
        .bind(site_id)
        .bind(peer_site)
        .bind(home_site)
        .bind(thread_id)
        .bind(&normalized)
        .bind(now_ms)
        .fetch_one(pool)
        .await?;
        if granted > 0 {
            return Ok(true);
        }
    }

    // 2. Check published post reference in this exact ThreadRef with an active member at `peer_site`.
    let member_ref: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM blob_post_refs r
         JOIN thread_memberships m
           ON m.site_id = r.site_id AND m.home_site = r.home_site AND m.thread_id = r.thread_id
         WHERE r.site_id = $1 AND r.home_site = $2 AND r.thread_id = $3 AND r.sha256 = $4
           AND m.member_site = $5 AND m.active = 1",
    )
    .bind(site_id)
    .bind(home_site)
    .bind(thread_id)
    .bind(&normalized)
    .bind(peer_site)
    .fetch_one(pool)
    .await?;

    Ok(member_ref > 0)
}

#[allow(clippy::too_many_arguments)]
async fn try_renew_expired_transfer_grant(
    pool: &SqlitePool,
    site_id: &str,
    peer_site: &str,
    home_site: &str,
    thread_id: &str,
    operation_id: &str,
    sha256: &str,
    now_ms: i64,
) -> FedResult<bool> {
    // Only the thread's home site may fetch pending submission bytes under an operation grant.
    if peer_site != home_site {
        return Ok(false);
    }

    // Reject if our local replica knows the thread has been revoked.
    let sync_state: Option<String> = sqlx::query_scalar(
        "SELECT sync_state FROM threads
         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
    )
    .bind(site_id)
    .bind(home_site)
    .bind(thread_id)
    .fetch_optional(pool)
    .await?;
    if sync_state.as_deref() == Some("revoked") {
        return Ok(false);
    }

    let pending_sub = sqlx::query(
        "SELECT status, actor_address FROM thread_pending_submissions
         WHERE site_id = $1 AND operation_id = $2 AND home_site = $3 AND thread_id = $4",
    )
    .bind(site_id)
    .bind(operation_id)
    .bind(home_site)
    .bind(thread_id)
    .fetch_optional(pool)
    .await?;
    let mut pending_sub_active = false;
    let mut sub_actor: Option<String> = None;
    if let Some(row) = pending_sub {
        let status: String = row.try_get("status")?;
        if status != "pending" {
            return Ok(false);
        }
        pending_sub_active = true;
        sub_actor = Some(row.try_get::<String, _>("actor_address")?);
    }

    let outbox_row = sqlx::query(
        "SELECT status, signed_op_json FROM peer_outbox
         WHERE site_id = $1 AND operation_id = $2 AND destination_site = $3
           AND home_site = $4 AND thread_id = $5",
    )
    .bind(site_id)
    .bind(operation_id)
    .bind(peer_site)
    .bind(home_site)
    .bind(thread_id)
    .fetch_optional(pool)
    .await?;
    let mut outbox_pending = false;
    let mut outbox_membership_id: Option<String> = None;
    let mut outbox_actor: Option<Address> = None;
    if let Some(row) = outbox_row {
        let status: String = row.try_get("status")?;
        if status != "pending" {
            return Ok(false);
        }
        outbox_pending = true;
        let signed_op_json: String = row.try_get("signed_op_json")?;
        if let Ok(signed) = serde_json::from_str::<SignedThreadOp>(&signed_op_json) {
            outbox_membership_id = signed
                .payload
                .membership_id
                .map(|m| m.hyphenated().to_string());
            outbox_actor = signed.payload.actor;
        }
    }

    let hold_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM blob_pending_holds
         WHERE site_id = $1 AND operation_id = $2 AND home_site = $3
           AND thread_id = $4 AND sha256 = $5",
    )
    .bind(site_id)
    .bind(operation_id)
    .bind(home_site)
    .bind(thread_id)
    .bind(sha256)
    .fetch_one(pool)
    .await?;
    let hold_active = hold_count > 0;

    if !(pending_sub_active || outbox_pending || hold_active) {
        return Ok(false);
    }

    // Verify the submitting author still holds active membership in `(site_id, home_site, thread_id)`.
    let membership_ok = if let Some(ref mid) = outbox_membership_id {
        let mrow = sqlx::query(
            "SELECT member_address, member_site, member_account_id
             FROM thread_memberships
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND membership_id = $4 AND active = 1",
        )
        .bind(site_id)
        .bind(home_site)
        .bind(thread_id)
        .bind(mid)
        .fetch_optional(pool)
        .await?;
        match mrow {
            Some(row) => {
                if let Some(ref actor) = outbox_actor {
                    let m_site: String = row.try_get("member_site")?;
                    let m_id: String = row.try_get("member_account_id")?;
                    m_site == actor.site && actor.discriminator_id() == Some(m_id.as_str())
                } else {
                    true
                }
            }
            None => false,
        }
    } else if let Some(actor_str) = outbox_actor
        .as_ref()
        .map(Address::as_canonical)
        .or(sub_actor)
    {
        if let Ok(parsed) = Address::from_str(&actor_str)
            && let Some(acct_id) = parsed.discriminator_id()
        {
            let cnt: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM thread_memberships
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                   AND member_site = $4 AND member_account_id = $5 AND active = 1",
            )
            .bind(site_id)
            .bind(home_site)
            .bind(thread_id)
            .bind(&parsed.site)
            .bind(acct_id)
            .fetch_one(pool)
            .await?;
            cnt > 0
        } else {
            let cnt: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM thread_memberships
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                   AND LOWER(member_address) = LOWER($4) AND active = 1",
            )
            .bind(site_id)
            .bind(home_site)
            .bind(thread_id)
            .bind(&actor_str)
            .fetch_one(pool)
            .await?;
            cnt > 0
        }
    } else {
        let cnt: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM thread_memberships
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND member_site = $1 AND active = 1",
        )
        .bind(site_id)
        .bind(home_site)
        .bind(thread_id)
        .fetch_one(pool)
        .await?;
        cnt > 0
    };

    if !membership_ok {
        return Ok(false);
    }

    sqlx::query(
        "UPDATE blob_transfer_grants
         SET expires_at = $7
         WHERE site_id = $1 AND peer_site_id = $2 AND home_site = $3 AND thread_id = $4
           AND operation_id = $5 AND sha256 = $6",
    )
    .bind(site_id)
    .bind(peer_site)
    .bind(home_site)
    .bind(thread_id)
    .bind(operation_id)
    .bind(sha256)
    .bind(now_ms + BLOB_TRANSFER_GRANT_RENEWAL_MS)
    .execute(pool)
    .await?;

    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::federation::db::FedDb;

    #[tokio::test]
    async fn peer_blob_scoping_checks_committed_and_target_peer() {
        let tmp = tempfile::tempdir().unwrap();
        let db = FedDb::open(tmp.path().join("s.db").to_str().unwrap())
            .await
            .unwrap();
        let sha_a = sha256_hex(b"blob-a");
        let sha_b = sha256_hex(b"blob-b");
        let sha_c = sha256_hex(b"blob-c");

        sqlx::query(
            "INSERT INTO blobs (site_id, sha256, media_type, size_bytes) VALUES
             ('site-a', $1, 'text/plain', 6),
             ('site-a', $2, 'text/plain', 6),
             ('site-a', $3, 'text/plain', 6)",
        )
        .bind(&sha_a)
        .bind(&sha_b)
        .bind(&sha_c)
        .execute(db.pool())
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO thread_memberships (membership_id, site_id, home_site, thread_id, member_address, member_site, member_account_id, member_kind, role, trigger_policy, active, created_at, updated_at)
             VALUES ('m1', 'site-a', 'site-a', 'th-1', 'bo@site-b~11111111-1111-4111-8111-111111111111', 'site-b', '11111111-1111-4111-8111-111111111111', 'human', 'read', 'mention', 1, '2026-12-26T00:00:00Z', '2026-12-26T00:00:00Z')",
        )
        .execute(db.pool())
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO blob_post_refs (site_id, home_site, thread_id, post_seq, sha256)
             VALUES ('site-a', 'site-a', 'th-1', 1, $1)",
        )
        .bind(&sha_a)
        .execute(db.pool())
        .await
        .unwrap();

        let expires = chrono::Utc::now().timestamp_millis() + 60_000;
        sqlx::query(
            "INSERT INTO blob_transfer_grants (id, site_id, peer_site_id, home_site, thread_id, operation_id, sha256, expires_at)
             VALUES ('g1', 'site-a', 'site-b', 'site-a', 'th-1', 'op-1', $1, $2)",
        )
        .bind(&sha_c)
        .bind(expires)
        .execute(db.pool())
        .await
        .unwrap();

        assert!(
            is_blob_authorized_for_peer(db.pool(), "site-a", "site-b", &sha_a)
                .await
                .unwrap()
        );
        assert!(
            is_blob_authorized_for_peer(db.pool(), "site-a", "site-b", &sha_c)
                .await
                .unwrap()
        );
        assert!(
            !is_blob_authorized_for_peer(db.pool(), "site-a", "site-c", &sha_a)
                .await
                .unwrap()
        );
        assert!(
            !is_blob_authorized_for_peer(db.pool(), "site-a", "site-c", &sha_c)
                .await
                .unwrap()
        );
        assert!(
            !is_blob_authorized_for_peer(db.pool(), "site-a", "site-b", &sha_b)
                .await
                .unwrap()
        );
    }

    #[test]
    fn guess_media_type_and_image_detection() {
        assert_eq!(guess_media_type("a.avif"), "image/avif");
        assert_eq!(guess_media_type("b.bmp"), "image/bmp");
        assert_eq!(guess_media_type("c.ico"), "image/x-icon");
        assert_eq!(guess_media_type("d.apng"), "image/apng");
        assert_eq!(guess_media_type("voice.mp3"), "audio/mpeg");
        assert_eq!(guess_media_type("clip.wav"), "audio/wav");
        assert_eq!(guess_media_type("track.ogg"), "audio/ogg");
        assert_eq!(guess_media_type("memo.m4a"), "audio/mp4");
        assert_eq!(guess_media_type("demo.mp4"), "video/mp4");
        assert_eq!(guess_media_type("screen.webm"), "video/webm");
        assert_eq!(guess_media_type("capture.mov"), "video/quicktime");
        assert!(is_image_filename("plot.PNG"));
        assert!(is_image_filename("photo.avif"));
        assert!(!is_image_filename("notes.txt"));
        assert!(!is_image_filename("archive.zip"));
        assert!(!is_image_filename("demo.mp4"));
        assert!(!is_image_filename("voice.mp3"));
    }
}
