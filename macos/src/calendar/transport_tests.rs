use super::*;

#[test]
fn transport_failures_keep_typed_certificate_errors_and_hide_details() {
    use ureq::rustls::{CertificateError, Error};
    for (certificate, expected) in [
        (CertificateError::UnknownIssuer, "证书不受信任"),
        (CertificateError::Expired, "证书不在有效期内"),
        (CertificateError::NotValidForName, "证书与服务器地址不匹配"),
    ] {
        let error = std::io::Error::new(std::io::ErrorKind::InvalidData, Error::InvalidCertificate(certificate));
        let failure = Failure::transport(&error);
        assert!(failure.message.contains(expected), "{}", failure.message);
    }
    let error = std::io::Error::other("https://private.example/secret?token=synthetic-secret");
    assert!(!Failure::transport(&error).message.contains("synthetic-secret"));
}

#[test]
fn transport_failures_preserve_ureq_dns_and_nested_timeouts() {
    let client = ureq::AgentBuilder::new()
        .resolver(|_: &str| Err(std::io::Error::from(std::io::ErrorKind::NotFound)))
        .build();
    let error = client.get("https://synthetic.invalid/").call().unwrap_err();
    assert_eq!(Failure::transport(&error).kind, "dns");
    let timeout = std::io::Error::new(std::io::ErrorKind::Other,
        std::io::Error::from(std::io::ErrorKind::TimedOut));
    assert_eq!(Failure::transport(&timeout).kind, "timeout");
}
