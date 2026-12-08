use super::*;
use memoswish_protocol::{CommunityAuthorProfileUpdate, ContentMetadata, DeckEdit, examples};

const PROPOSE: &str = "community_publish_propose";
const REPORTS: &str = "community_owner_card_reports";
const STATUS: &str = "community_publication_status";
const SCOPE: &str = "community:publish";

async fn tool(f: &Fixture, token: &str, name: &str, args: &Value) -> Value {
    let (status, _, body) = mcp(f, token, name, args.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    serde_json::from_str::<Value>(&body).unwrap()["result"].clone()
}

async fn publication_case(database: Option<String>, limit: u32) {
    let base = "https://example.com/study";
    let oauth = OAuthConfig {
        enabled: true,
        issuer: base.into(),
        public_base_url: base.into(),
        mcp_resource: format!("{base}/mcp"),
        ..Default::default()
    };
    let resource_policy =
        memoswish_auth::quota::ResourceLimits { agent_proposals_per_15_minutes: limit, ..Default::default() };
    let f = fixture_with_community(database, oauth, Some(base), resource_policy).await;
    let jwt = f.st.services.auth.authenticate(Some(&f.jwt)).await.unwrap();
    let api = f.st.services.auth.create_api_token(&jwt, "Wildcard", vec!["*".into()], None).await.unwrap();
    for credential in [&f.jwt, &api.plaintext] {
        for name in [PROPOSE, STATUS, REPORTS] {
            let result = tool(&f, credential, name, &json!({})).await;
            assert_eq!(result["isError"], true);
            assert!(result["content"][0]["text"].as_str().unwrap().contains("[forbidden]"));
        }
    }
    let default_client = client(&f).await;
    assert!(!f.oauth.client(&default_client).await.unwrap().scopes.iter().any(|s| s == SCOPE));
    let mut registration = registration();
    registration["scope"] = json!("content:read content:write community:publish");
    let (status, _, registered) = send(&f, json_req("/oauth/register", registration, None)).await;
    assert_eq!(status, StatusCode::CREATED);
    let client = serde_json::from_str::<Value>(&registered).unwrap()["client_id"].as_str().unwrap().to_owned();
    let issue = async |scope: &str, tenant: &str| {
        let b = start(&f, &client, scope).await;
        let (status, headers, html) = send(
            &f,
            post(
                "/oauth/login",
                &[
                    ("request_id", &b.id),
                    ("csrf", &b.csrf),
                    ("email", "ada@example.com"),
                    ("password", "password123"),
                    ("tenant_id", tenant),
                ],
                Some(&b.cookie),
                None,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let b = browser(&headers, html);
        assert_eq!(b.html.contains(SCOPE), scope.contains(SCOPE));
        let code = approve(&f, &b, base).await;
        let mut fields = redeem(&client, &code);
        fields.iter_mut().find(|(key, _)| *key == "resource").unwrap().1 = &f.oauth.config.mcp_resource;
        let (status, _, body) = send(&f, post("/oauth/token", &fields, None, None)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        serde_json::from_str::<Value>(&body).unwrap()["access_token"].as_str().unwrap().to_owned()
    };
    let writer = issue("content:write", &f.tenant).await;
    for name in [PROPOSE, STATUS, REPORTS] {
        let (s, h, _) = mcp(&f, &writer, name, json!({})).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert!(h[header::WWW_AUTHENTICATE].to_str().unwrap().contains(SCOPE));
    }
    let token = issue(SCOPE, &f.tenant).await;
    let other_grant = issue(SCOPE, &f.tenant).await;
    let reviewer = issue("content:read community:publish", &f.tenant).await;
    assert_eq!(mcp(&f, &token, REPORTS, json!({})).await.0, StatusCode::FORBIDDEN);
    let account =
        f.st.services
            .auth
            .login_session(&memoswish_protocol::LoginRequest {
                email: "ada@example.com".into(),
                password: "password123".into(),
            })
            .await
            .unwrap();
    let session =
        f.st.services.auth.select_session_workspace(&account.access_token, &f.tenant).await.unwrap().access_token;
    let human = f.st.services.auth.authenticate(Some(&session)).await.unwrap();
    let deck = examples::sample_deck();
    let card = examples::sample_card();
    let mut draft = card.clone();
    draft.id = memoswish_core::ids::new_id();
    draft.content = Some(ContentMetadata {
        publication: "draft".into(),
        provenance: Default::default(),
        observed_generation: None,
    });
    let mut other_draft = draft.clone();
    other_draft.id = memoswish_core::ids::new_id();
    f.st.repo
        .insert_deck_with_cards(&f.tenant, &deck, &[card.clone(), draft.clone(), other_draft.clone()])
        .await
        .unwrap();
    let mut args = json!({"source_deck_id":deck.id,"source_deck_revision":1,"cards":[],
        "target":{"action":"publish"},"title":"Squares","description":"Geometry","tags":[],"language":"en",
        "pseudonym":"Paper","credits":"Paper","sources":["Original lesson"],"rights_statement":"Original writing","modification_note":"First edition"});
    args["cards"] = json!([{"card_id":draft.id,"revision":draft.revision},{"card_id":other_draft.id,"revision":other_draft.revision}]);
    let result = tool(&f, &token, PROPOSE, &args).await;
    let message = result["content"][0]["text"].as_str().unwrap();
    for part in [&draft.id, &other_draft.id, "card_publish"] {
        assert!(message.contains(part));
    }
    assert!(f.st.repo.pending(&f.tenant, &human).await.unwrap().is_empty());
    args["cards"] = json!([{"card_id":card.id,"revision":card.revision}]);
    assert!(tool(&f, &token, PROPOSE, &args).await["content"][0]["text"].as_str().unwrap().contains("pseudonym"));
    f.st.repo
        .set_author_profile(&f.tenant, &human, &CommunityAuthorProfileUpdate { pseudonym: "Paper".into() })
        .await
        .unwrap();
    let propose = async |credential: &str, args: &Value| {
        let r = tool(&f, credential, PROPOSE, args).await;
        assert_eq!(r["isError"], false, "{r}");
        r["structuredContent"].clone()
    };
    let staged = propose(&token, &args).await;
    assert_eq!(staged["summary"]["title"], "Squares");
    assert_eq!(staged["summary"]["card_count"], 1);
    assert_eq!(staged["summary"]["license"], "CC-BY-SA-4.0");
    let id = staged["proposal_id"].as_str().unwrap();
    assert_eq!(staged["confirmation_url"], format!("{base}/community/confirm/{id}"));
    let query = json!({"proposal_id":id});
    let lookup = async |token: &str| tool(&f, token, STATUS, &query).await;
    assert_eq!(lookup(&token).await["structuredContent"]["status"], "pending");
    assert_eq!(lookup(&other_grant).await["isError"], true);
    let pending = f.st.repo.pending(&f.tenant, &human).await.unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].client_label.as_deref(), Some(client.as_str()));
    assert_eq!(pending[0].receipt.snapshot_digest.as_str(), staged["snapshot_digest"]);
    let command = |r: &Value| json!({"proposal_id":r["proposal_id"],"snapshot_digest":r["snapshot_digest"],"license":"CC-BY-SA-4.0"});
    let approve = async |token: &str, cmd: Value| send(&f, json_req("/v1/community/approvals", cmd, Some(token))).await;
    assert_eq!(approve(&token, command(&staged)).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(approve(&api.plaintext, command(&staged)).await.0, StatusCode::FORBIDDEN);
    let mut wrong = command(&staged);
    wrong["snapshot_digest"] = json!("0".repeat(64));
    assert_eq!(approve(&session, wrong).await.0, StatusCode::CONFLICT);
    let (a, b) = tokio::join!(approve(&session, command(&staged)), approve(&session, command(&staged)));
    assert_eq!(a.0, StatusCode::OK, "{}", a.2);
    assert_eq!(a.2, b.2);
    let public = lookup(&token).await["structuredContent"].clone();
    assert_eq!(public["status"], "approved");
    assert_eq!(public["publication"]["public_version"], 1);
    let report = json!({"public_deck_id":public["publication"]["public_deck_id"],"public_version":1,
        "card_id":"card-1","reason":"unclear","note":"operator-only note"});
    assert_eq!(send(&f, json_req("/v1/community/reports", report, Some(&session))).await.0, StatusCode::NO_CONTENT);
    let reports = tool(&f, &reviewer, REPORTS, &json!({})).await;
    let group = &reports["structuredContent"]["groups"][0];
    assert_eq!(group["target"]["card_id"], "card-1");
    assert_eq!(group["categories"], json!({"unclear":1}));
    assert!(!reports.to_string().contains("operator-only note"));
    let (_, _, html) =
        send(&f, get(&format!("/c/{}", public["publication"]["public_deck_id"].as_str().unwrap()))).await;
    assert!(html.contains("Squares") && html.contains("Paper"));

    let stale = propose(&token, &args).await;
    f.st.repo
        .edit_deck(
            &f.tenant,
            &human,
            &deck.id,
            &DeckEdit {
                expected_revision: 1,
                title: "New title".into(),
                description: "".into(),
                language: "en".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(approve(&session, command(&stale)).await.0, StatusCode::CONFLICT);
    args["source_deck_revision"] = json!(2);
    let revoked = propose(&other_grant, &args).await;
    let grant = f.st.repo.oauth_token(&digest(&other_grant)).await.unwrap().unwrap().grant;
    f.st.repo.oauth_revoke(&f.tenant, &grant.id).await.unwrap();
    assert_eq!(approve(&session, command(&revoked)).await.0, StatusCode::FORBIDDEN);
    let expired = propose(&token, &args).await;
    let expired_id = expired["proposal_id"].as_str().unwrap();
    let url = f.st.config.database_url();
    let expire = "UPDATE community_proposals SET expires_at_ms=0 WHERE proposal_id=$1";
    if url.starts_with("sqlite:") {
        let pool = sqlx::SqlitePool::connect(&url).await.unwrap();
        sqlx::query(expire).bind(expired_id).execute(&pool).await.unwrap();
        pool.close().await;
    } else {
        #[cfg(feature = "postgres")]
        {
            let pool = sqlx::PgPool::connect(&url).await.unwrap();
            sqlx::query(expire).bind(expired_id).execute(&pool).await.unwrap();
            pool.close().await;
        }
    }
    let state = tool(&f, &token, STATUS, &json!({"proposal_id":expired_id})).await;
    assert_eq!(state["structuredContent"]["status"], "expired");
    assert_eq!(approve(&session, command(&expired)).await.0, StatusCode::CONFLICT);
    for _ in 4..limit - 1 {
        let r = propose(&token, &args).await;
        f.st.repo.reject(&f.tenant, &human, r["proposal_id"].as_str().unwrap()).await.unwrap();
        let lookup = tool(&f, &token, STATUS, &json!({"proposal_id":r["proposal_id"]})).await;
        assert_eq!(lookup["structuredContent"]["status"], "rejected");
    }
    // 窗口内最后一份提案属于另一个工作区。删除该工作区应擦除正文，但保留账户用量。
    let mut other = f.st.repo.get_tenant(&f.tenant).await.unwrap().unwrap();
    other.id = memoswish_core::ids::new_id();
    f.st.repo.upsert_tenant(&other).await.unwrap();
    f.st.repo.membership_join(&other.id, &f.user, memoswish_core::Role::Owner).await.unwrap();
    let other_token = issue(SCOPE, &other.id).await;
    let session = f.st.services.auth.select_session_workspace(&account.access_token, &other.id).await.unwrap();
    let owner = f.st.services.auth.authenticate(Some(&session.access_token)).await.unwrap();
    f.st.repo
        .set_author_profile(&other.id, &owner, &CommunityAuthorProfileUpdate { pseudonym: "Paper".into() })
        .await
        .unwrap();
    f.st.repo.insert_deck_with_cards(&other.id, &deck, std::slice::from_ref(&card)).await.unwrap();
    let mut other_args = args.clone();
    other_args["source_deck_revision"] = json!(1);
    propose(&other_token, &other_args).await;
    f.st.repo
        .delete_workspace(&owner, &memoswish_core::lifecycle::DeleteWorkspace { confirmed_tenant_id: other.id.clone() })
        .await
        .unwrap();
    let limited = tool(&f, &token, PROPOSE, &args).await;
    assert_eq!(limited["isError"], true);
    assert!(limited["content"][0]["text"].as_str().unwrap().contains("quota_exceeded"));
    // 模拟一个名额到期，验证其余名额继续占用窗口。
    macro_rules! expire_usage {
        ($pool:expr) => {{
            let pool = $pool;
            let contents: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM community_proposals WHERE tenant_id=$1")
                .bind(&other.id).fetch_one(&pool).await.unwrap();
            assert_eq!(contents, 0);
            let changed = sqlx::query("UPDATE community_proposal_usage SET expires_at_ms=0 WHERE id=(SELECT MIN(id) FROM community_proposal_usage WHERE user_id=$1)")
                .bind(&f.user).execute(&pool).await.unwrap();
            assert_eq!(changed.rows_affected(), 1);
            pool.close().await;
        }};
    }
    if url.starts_with("sqlite:") {
        expire_usage!(sqlx::SqlitePool::connect(&url).await.unwrap());
    } else {
        #[cfg(feature = "postgres")]
        expire_usage!(sqlx::PgPool::connect(&url).await.unwrap());
    }
    propose(&token, &args).await;
    assert!(tool(&f, &token, PROPOSE, &args).await["content"][0]["text"].as_str().unwrap().contains("quota_exceeded"));
    f.cleanup().await;
}

#[tokio::test]
async fn sqlite_agent_community_publication() {
    let id = memoswish_core::ids::new_id();
    publication_case(Some(format!("sqlite:file:community-{id}?mode=memory&cache=shared")), 10).await;
}

#[cfg(feature = "postgres")]
#[test]
#[ignore = "integration: requires PostgreSQL"]
fn postgres_agent_community_publication() {
    memoswish_storage::pg_test_support::run_pg_test(|owner| async move {
        let (database, url) = crate::feature_tests::postgres_database(&owner).await;
        publication_case(Some(url), 6).await;
        database.cleanup().await;
    });
}
