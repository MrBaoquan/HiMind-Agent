//! Weixin's signed CDN upload and native file item. See the pinned Octop
//! attribution in the native IM reuse decision. Only host-provided bytes enter here.

use aes_gcm::aes::{
    cipher::{Block, BlockEncrypt, KeyInit},
    Aes128,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use md5::{Digest, Md5};
use serde_json::{json, Value};
use url::Url;

pub(super) const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
pub(super) const CDN_ORIGIN: &str = "https://novac2c.cdn.weixin.qq.com";
const UPLOAD_PATH: &str = "/c2c/upload";
const MAX_UPLOAD_FIELD_BYTES: usize = 8 * 1024;

pub(super) struct FileUpload {
    filename: String,
    raw_md5: String,
    raw_len: usize,
    encrypted_size: usize,
    key_hex: String,
}

impl FileUpload {
    pub(super) fn new(filename: &str, data: &[u8], key: &[u8; 16]) -> Option<Self> {
        // A protocol filename is a single controlled label, never a local path.
        if !matches!(filename, "index.csv" | "summary.md")
            || data.is_empty()
            || data.len() > MAX_FILE_BYTES
        {
            return None;
        }
        let key_hex = key.iter().map(|byte| format!("{byte:02x}")).collect();
        Some(Self {
            filename: filename.into(),
            raw_md5: format!("{:x}", Md5::digest(data)),
            raw_len: data.len(),
            encrypted_size: (data.len() / 16 + 1) * 16,
            key_hex,
        })
    }

    pub(super) fn request(&self, to_user_id: &str, file_key: &str, channel_version: &str) -> Value {
        json!({
            "filekey": file_key,
            "media_type": 3,
            "to_user_id": to_user_id,
            "rawsize": self.raw_len,
            "rawfilemd5": self.raw_md5,
            "filesize": self.encrypted_size,
            "no_need_thumb": true,
            "aeskey": self.key_hex,
            "base_info": { "channel_version": channel_version },
        })
    }

    pub(super) fn encrypted_body(&self, bytes: &[u8], key: &[u8; 16]) -> Vec<u8> {
        // iLink requires AES-128 ECB with PKCS#7 here. The signed upload and
        // message transport are still TLS; this is not a general storage format.
        let mut body = Vec::with_capacity(self.encrypted_size);
        body.extend_from_slice(bytes);
        body.resize(
            self.encrypted_size,
            (self.encrypted_size - self.raw_len) as u8,
        );
        let cipher = Aes128::new(key.into());
        for chunk in body.chunks_exact_mut(16) {
            let mut block = Block::<Aes128>::default();
            block.copy_from_slice(chunk);
            cipher.encrypt_block(&mut block);
            chunk.copy_from_slice(&block);
        }
        body
    }

    pub(super) fn file_item(&self, encrypted_param: &str) -> Option<Value> {
        valid_token(encrypted_param).then(|| {
            json!({
                "type": 4,
                "file_item": {
                    "media": {
                        "encrypt_query_param": encrypted_param,
                        "aes_key": STANDARD.encode(&self.key_hex),
                        "encrypt_type": 1,
                    },
                    "file_name": self.filename,
                    "len": self.raw_len.to_string(),
                    "rawfilemd5": self.raw_md5,
                }
            })
        })
    }
}

pub(super) fn upload_url(reply: &Value, file_key: &str) -> Option<Url> {
    let reply = reply
        .get("data")
        .filter(|value| value.is_object())
        .unwrap_or(reply);
    if let Some(full_url) = aliased(reply, "upload_full_url", "uploadFullUrl")? {
        let url = Url::parse(full_url).ok()?;
        return valid_upload_url(&url).then_some(url);
    }
    let param = aliased(reply, "upload_param", "uploadParam")??;
    let mut url = Url::parse(CDN_ORIGIN).ok()?;
    url.set_path(UPLOAD_PATH);
    url.query_pairs_mut()
        .append_pair("encrypted_query_param", param)
        .append_pair("filekey", file_key);
    Some(url)
}

fn aliased<'a>(value: &'a Value, snake: &str, camel: &str) -> Option<Option<&'a str>> {
    match (value.get(snake), value.get(camel)) {
        (None, None) => Some(None),
        (Some(left), Some(right)) if left != right => None,
        (Some(value), _) | (_, Some(value)) => {
            value.as_str().filter(|value| valid_token(value)).map(Some)
        }
    }
}

fn valid_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_UPLOAD_FIELD_BYTES
        && value.bytes().all(|b| matches!(b, 0x21..=0x7e))
}

fn valid_upload_url(url: &Url) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some("novac2c.cdn.weixin.qq.com")
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && url.path() == UPLOAD_PATH
        && url.query().is_some_and(valid_token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypted_body_and_file_item_match_pinned_wire_contract() {
        let raw = b"hello\n";
        let key = [0; 16];
        let upload = FileUpload::new("index.csv", raw, &key).unwrap();
        let request = upload.request("authorized-recipient", "fixed-file-key", "1.0.2");
        assert_eq!(request["rawfilemd5"], "b1946ac92492d2347c6235b4d2611184");
        assert_eq!(request["filesize"], 16);
        let ciphertext = upload.encrypted_body(raw, &key);
        let wire_hex: String = ciphertext
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(wire_hex, "4426f0a2e1eb1a8be1b4f75e10264df1");
        let item = upload.file_item("signed-query").unwrap();
        assert_eq!(item["file_item"]["len"], "6");
        assert_eq!(item["file_item"]["file_name"], "index.csv");
        assert_eq!(
            item["file_item"]["media"]["aes_key"],
            "MDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDA="
        );
        assert!(upload.file_item("bad\r\nheader").is_none());
        assert!(FileUpload::new("../index.csv", raw, &key).is_none());
        assert!(FileUpload::new("index.csv", b"", &key).is_none());
    }

    #[test]
    fn upload_destination_and_aliases_are_checked_before_bytes_leave_the_host() {
        let valid = "https://novac2c.cdn.weixin.qq.com/c2c/upload?q=fixed";
        assert_eq!(
            upload_url(&json!({"data":{"uploadFullUrl":valid}}), "fixture")
                .unwrap()
                .as_str(),
            valid
        );
        let from_param = upload_url(&json!({"upload_param":"signed+&/="}), "fixed key").unwrap();
        assert_eq!(
            from_param.query_pairs().collect::<Vec<_>>(),
            [
                ("encrypted_query_param".into(), "signed+&/=".into()),
                ("filekey".into(), "fixed key".into())
            ]
        );
        for invalid in [
            "http://novac2c.cdn.weixin.qq.com/c2c/upload?q=x",
            "https://novac2c.cdn.weixin.qq.com.example.com/c2c/upload?q=x",
            "https://novac2c.cdn.weixin.qq.com:444/c2c/upload?q=x",
            "https://operator@novac2c.cdn.weixin.qq.com/c2c/upload?q=x",
            "https://novac2c.cdn.weixin.qq.com/c2c/download?q=x",
            "https://novac2c.cdn.weixin.qq.com/c2c/upload?q=x#fragment",
        ] {
            assert!(upload_url(
                &json!({"upload_full_url":invalid,"upload_param":"fallback"}),
                "fixture"
            )
            .is_none());
        }
        assert!(upload_url(&json!({"upload_param":"a","uploadParam":"b"}), "fixture").is_none());
    }
}
