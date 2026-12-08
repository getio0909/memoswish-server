//! 已录制词句的类型、大小和公开投影身份。

use crate::{CoreError, CoreResult, assets::validate_asset_ref};
use memoswish_protocol::{AssetRef, CardFace, ContentBlock, PublicDeckSnapshot};

pub const MAX_RECORDING_BYTES: usize = 200 * 1024;
pub const MAX_RECORDING_SECONDS: u64 = 15;

pub fn extension(mime: &str) -> CoreResult<&'static str> {
    match mime {
        "audio/mpeg" => Ok("mp3"),
        "audio/ogg" => Ok("ogg"),
        _ => Err(CoreError::invalid("pronunciation audio must be MP3 or Ogg")),
    }
}

pub fn validate_reference(asset: &AssetRef) -> CoreResult<()> {
    validate_asset_ref(asset)?;
    extension(&asset.mime)?;
    if asset.bytes == 0 || asset.bytes > MAX_RECORDING_BYTES as u64 {
        return Err(CoreError::invalid("pronunciation audio must be at most 200 KiB"));
    }
    Ok(())
}

pub fn face_recordings(face: &CardFace) -> impl Iterator<Item = &AssetRef> {
    face.title_pronunciation_audio
        .iter()
        .flatten()
        .chain(face.blocks.iter().filter_map(ContentBlock::pronunciation_audio))
}

pub fn snapshot_recordings(snapshot: &PublicDeckSnapshot) -> impl Iterator<Item = &AssetRef> {
    snapshot
        .cards
        .iter()
        .flat_map(|card| card.front.iter().chain(&card.back))
        .filter_map(|block| block.pronunciation_audio())
}

pub fn public_reference(source: &AssetRef) -> CoreResult<AssetRef> {
    validate_reference(source)?;
    Ok(AssetRef {
        key: format!("{}.{}", source.sha256, extension(&source.mime)?),
        url: String::new(),
        ..source.clone()
    })
}

pub fn tenant_reference(tenant: &str, source: &AssetRef) -> CoreResult<AssetRef> {
    let mut reference = public_reference(source)?;
    reference.key = format!("tenants/{tenant}/pronunciation/{}", reference.key);
    validate_asset_ref(&reference)?;
    Ok(reference)
}

pub fn render_snapshot_recordings(snapshot: &mut PublicDeckSnapshot, id: &str, version: u32) {
    for block in snapshot.cards.iter_mut().flat_map(|card| card.front.iter_mut().chain(&mut card.back)) {
        if let Some(asset) = block.pronunciation_audio_mut() {
            asset.url = format!("/v1/community/decks/{id}/versions/{version}/pronunciation/{}", asset.key);
        }
    }
}
