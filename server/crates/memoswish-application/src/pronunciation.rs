//! 录音使用受租户额度、擦除和交付校验保护的对象存储。
use crate::{Services, asset_delivery};
use memoswish_core::{
    CoreError, CoreResult, Permission, Principal,
    community::CatalogViewer,
    ids::sha256_hex,
    pronunciation::{face_recordings, snapshot_recordings, tenant_reference, validate_reference},
    store::StoredObject,
};
use memoswish_protocol::{
    AssetRef, Card, CardDraft, CommunityApproval, CommunityFork, CommunityForkReceipt, CommunityForkUpdate,
    CommunityForkUpdateReceipt, PublicDeckDetail,
};
use std::collections::HashSet;

fn missing() -> CoreError {
    CoreError::NotFound("pronunciation audio".into())
}

fn verify(asset: &AssetRef, object: &StoredObject) -> CoreResult<()> {
    if object.bytes.len() as u64 != asset.bytes
        || object.mime != asset.mime
        || sha256_hex(&object.bytes) != asset.sha256
    {
        return Err(CoreError::Conflict("pronunciation audio integrity mismatch".into()));
    }
    Ok(())
}

async fn validate_bytes(mime: String, bytes: Vec<u8>) -> CoreResult<Vec<u8>> {
    tokio::task::spawn_blocking(move || memoswish_content::pronunciation::validate_recording_bytes(&mime, bytes))
        .await
        .map_err(CoreError::internal)?
}

impl Services {
    /// 只有已校验的内容才写入同租户的内容寻址目录，重试可重用已有对象。
    pub async fn upload_pronunciation(&self, p: &Principal, mime: &str, bytes: Vec<u8>) -> CoreResult<AssetRef> {
        p.require(Permission::MediaWrite)?;
        self.auth.require_privacy_collection(p).await?;
        self.limiter.check(&p.tenant_id, 1.0).await?;
        let source = AssetRef {
            key: "upload".into(),
            url: String::new(),
            mime: mime.into(),
            bytes: bytes.len() as u64,
            sha256: sha256_hex(&bytes),
        };
        let asset = tenant_reference(&p.tenant_id, &source)?;
        let bytes = validate_bytes(mime.into(), bytes).await?;
        self.store_pronunciation(&asset, bytes).await?;
        Ok(asset)
    }

    async fn stored_pronunciation(&self, asset: &AssetRef) -> CoreResult<Option<StoredObject>> {
        validate_reference(asset)?;
        let object = self.media.store().read_legacy(&asset.key, asset.bytes).await?;
        if let Some(object) = &object {
            verify(asset, object)?;
        }
        Ok(object)
    }

    async fn store_pronunciation(&self, asset: &AssetRef, bytes: Vec<u8>) -> CoreResult<()> {
        if self.stored_pronunciation(asset).await?.is_none() {
            let receipt = self.media.store().put(&asset.key, bytes, &asset.mime).await?;
            if receipt.key != asset.key
                || receipt.bytes != asset.bytes
                || receipt.mime != asset.mime
                || receipt.sha256 != asset.sha256
            {
                return Err(CoreError::Conflict("pronunciation upload receipt mismatch".into()));
            }
        }
        Ok(())
    }

    pub(crate) async fn validate_pronunciation_drafts(&self, p: &Principal, drafts: &[CardDraft]) -> CoreResult<()> {
        p.require(Permission::ContentWrite)?;
        let mut seen = HashSet::new();
        let repo = self.community();
        let store = self.media.store();
        for asset in drafts.iter().flat_map(|draft| [&draft.front, &draft.back]).flat_map(face_recordings) {
            validate_reference(asset)?;
            if !asset.key.starts_with(&p.asset_prefix()) {
                return Err(missing());
            }
            if !seen.insert((&asset.key, &asset.sha256, &asset.mime, asset.bytes)) {
                continue;
            }
            if asset.key == tenant_reference(&p.tenant_id, asset)?.key {
                // 此目录只由校验过的上传、发布及社区复制写入。
                self.stored_pronunciation(asset).await?.ok_or_else(missing)?;
                continue;
            }
            let object = asset_delivery::read(repo.as_ref(), store.as_ref(), p, &asset.key, "content", None).await?;
            verify(asset, &object)?;
            validate_bytes(asset.mime.clone(), object.bytes).await?;
        }
        Ok(())
    }

    pub(crate) async fn validate_import_recordings(&self, p: &Principal, cards: &[Card]) -> CoreResult<()> {
        let repo = self.community();
        let store = self.media.store();
        let mut seen = HashSet::new();
        for asset in cards.iter().flat_map(|card| [&card.front, &card.back]).flat_map(face_recordings) {
            validate_reference(asset)?;
            if !seen.insert((&asset.key, &asset.sha256, &asset.mime, asset.bytes)) {
                continue;
            }
            let object = asset_delivery::read_for_import(repo.as_ref(), store.as_ref(), p, asset).await?;
            validate_bytes(asset.mime.clone(), object.bytes).await?;
        }
        Ok(())
    }

    pub async fn approve_community_with_recordings(
        &self,
        p: &Principal,
        q: &CommunityApproval,
        base: Option<&str>,
    ) -> CoreResult<PublicDeckDetail> {
        let repo = self.community();
        let store = self.media.store();
        for (owner, source) in repo.approval_recording_sources(&p.tenant_id, p, q).await? {
            let target = tenant_reference(&p.tenant_id, &source)?;
            if self.stored_pronunciation(&target).await?.is_some() {
                continue;
            }
            let object =
                asset_delivery::read(repo.as_ref(), store.as_ref(), p, &source.key, "content", Some(&owner)).await?;
            verify(&source, &object)?;
            let bytes = validate_bytes(source.mime, object.bytes).await?;
            self.store_pronunciation(&target, bytes).await?;
        }
        repo.approve_with_recordings(&p.tenant_id, p, q, base, true).await
    }

    pub async fn read_public_pronunciation(
        &self,
        viewer: CatalogViewer<'_>,
        id: &str,
        version: u32,
        clip: &str,
    ) -> CoreResult<StoredObject> {
        let repo = self.community();
        let asset = repo.catalog_recording(viewer, id, version, clip).await?.ok_or_else(missing)?;
        let object = self.stored_pronunciation(&asset).await?.ok_or_else(missing)?;
        if repo.catalog_recording(viewer, id, version, clip).await?.as_ref() != Some(&asset) {
            return Err(missing());
        }
        Ok(object)
    }

    async fn copy_community_pronunciation(&self, p: &Principal, detail: &PublicDeckDetail) -> CoreResult<()> {
        let viewer = CatalogViewer::Account { user_id: &p.user_id };
        let repo = self.community();
        let mut seen = HashSet::new();
        for source in snapshot_recordings(&detail.snapshot).filter(|source| seen.insert(&source.key)) {
            let target = tenant_reference(&p.tenant_id, source)?;
            if self.stored_pronunciation(&target).await?.is_some() {
                continue;
            }
            let source = repo
                .catalog_recording(viewer, &detail.public_deck_id, detail.public_version, &source.key)
                .await?
                .ok_or_else(missing)?;
            let object = self.stored_pronunciation(&source).await?.ok_or_else(missing)?;
            self.store_pronunciation(&target, object.bytes).await?;
        }
        Ok(())
    }

    pub async fn fork_community_with_recordings(
        &self,
        p: &Principal,
        q: &CommunityFork,
        limit: Option<i64>,
        base: Option<&str>,
    ) -> CoreResult<CommunityForkReceipt> {
        let repo = self.community();
        let detail = repo.fork_recording_source(&p.tenant_id, p, q).await?;
        self.copy_community_pronunciation(p, &detail).await?;
        repo.fork_with_recordings(&p.tenant_id, p, q, limit, base, true).await
    }

    pub async fn update_community_with_recordings(
        &self,
        p: &Principal,
        q: &CommunityForkUpdate,
        limit: Option<i64>,
        base: Option<&str>,
    ) -> CoreResult<CommunityForkUpdateReceipt> {
        let repo = self.community();
        if let Some(detail) = repo.fork_update_recording_source(&p.tenant_id, p, q).await? {
            self.copy_community_pronunciation(p, &detail).await?;
        }
        repo.update_fork_with_recordings(&p.tenant_id, p, q, limit, base, true).await
    }
}
