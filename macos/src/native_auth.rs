//! 只读解密本机 Electron 登录缓存，不续期、不回写原客户端文件。
use base64::{engine::general_purpose::STANDARD,Engine};
use ring::aead;
use std::path::Path;

pub(super) fn decrypt(key:&[u8],encoded:&str)->Result<String,()>{
    let blob=STANDARD.decode(encoded).map_err(|_|())?;
    if !blob.starts_with(b"v10") || blob.len()<31{return Err(());}
    let nonce=aead::Nonce::try_assume_unique_for_key(&blob[3..15]).map_err(|_|())?;
    let key=aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_256_GCM,key).map_err(|_|())?);
    let mut sealed=blob[15..].to_vec();
    let plain=key.open_in_place(nonce,aead::Aad::empty(),&mut sealed).map_err(|_|())?;
    String::from_utf8(plain.to_vec()).map_err(|_|())
}

pub(super) fn key(_path:&Path)->Result<Vec<u8>,()>{Err(())}
