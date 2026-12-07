//! 服务端出站 HTTPS 共用 WebPKI 信任根与 AWS-LC 密钥交换配置。
use rustls::{ClientConfig, RootCertStore, crypto::aws_lc_rs};
use std::sync::{Arc, LazyLock};

/// SQLx 的 verify-ca 校验器使用进程默认提供者，嵌入式宿主可预先选择自己的提供者。
pub fn ensure_default_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        // 并发调用时第一个安装成功的提供者生效。
        let _ = aws_lc_rs::default_provider().install_default();
    }
}

pub fn client_config() -> ClientConfig {
    static CONFIG: LazyLock<ClientConfig> = LazyLock::new(|| {
        let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let mut config = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .expect("AWS-LC supports the default TLS versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        config
    });
    CONFIG.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outbound_https_prefers_hybrid_key_exchange() {
        let config = client_config();
        let groups = &config.crypto_provider().kx_groups;
        assert_eq!(groups.first().unwrap().name(), rustls::NamedGroup::X25519MLKEM768);
        assert!(groups.iter().any(|g| g.name() == rustls::NamedGroup::X25519));
    }
}
