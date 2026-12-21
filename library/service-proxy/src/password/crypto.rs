use std::io::{BufReader, Cursor, Read};

use pgp::{
    composed::{
        DecryptionOptions, Deserializable, Message, MessageBuilder, SignedSecretKey, TheRing,
    },
    crypto::sym::SymmetricKeyAlgorithm,
    types::{KeyDetails, Password},
};
use zeroize::Zeroizing;

/// 已解锁的 GPG 私钥：私钥包（含公钥部分）与解锁口令共同持有，
/// 口令可能为空（无口令保护的私钥）。仅在密钥保险库 actor 线程内使用，绝不跨 NAPI 传出。
pub(crate) struct VaultKey {
    /// 主密钥指纹，大写十六进制，供界面展示与核对。
    pub(crate) fingerprint: String,
    key: SignedSecretKey,
    password: Password,
}

/// 加密目标公钥：主密钥或加密子钥。
enum EncTarget<'a> {
    Primary(&'a pgp::packet::PublicKey),
    Sub(&'a pgp::packet::PublicSubkey),
}

/// 解析 armor 私钥并用口令解锁，通过一次加密→解密回环验证口令正确、私钥可用。
pub(crate) fn unlock(armor: &str, passphrase: Option<&str>) -> Result<VaultKey, String> {
    let (key, _headers) = SignedSecretKey::from_armor_single(Cursor::new(armor))
        .map_err(|_| "私钥内容无法解析，请确认从电脑导出的是完整 GPG 私钥".to_owned())?;
    let password = match passphrase {
        Some(value) if !value.is_empty() => Password::from(value.to_owned()),
        _ => Password::empty(),
    };
    let vault = VaultKey {
        fingerprint: format!("{:X}", key.primary_key.fingerprint()),
        key,
        password,
    };
    // 回环验证：口令错误或私钥无加密能力时在此报错，避免之后每次解密才失败。
    let targets = encryption_targets(&vault.key);
    if targets.is_empty() {
        return Err("私钥中没有可用于加密的密钥".to_owned());
    }
    let probe = encrypt_internal(&targets, "loki-assistant")?;
    decrypt(&vault, &probe)?;
    Ok(vault)
}

/// 解密 OpenPGP 密文，返回明文内容。
pub(crate) fn decrypt(vault: &VaultKey, ciphertext: &[u8]) -> Result<String, String> {
    plaintext_message(vault, ciphertext)?
        .as_data_string()
        .map_err(|_| "解密结果不是有效的文本内容".to_owned())
}

/// 完整读取并校验明文后才交给调用者，预留一个字节识别超限。
pub(crate) fn decrypt_document(
    vault: &VaultKey,
    ciphertext: &[u8],
    limit: usize,
) -> Result<Zeroizing<Vec<u8>>, String> {
    let mut plaintext = Zeroizing::new(Vec::new());
    plaintext_message(vault, ciphertext)?
        .take((limit as u64).saturating_add(1))
        .read_to_end(&mut plaintext)
        .map_err(|_| "解密失败，密文不完整或未通过完整性校验".to_owned())?;
    if plaintext.len() > limit {
        return Err("解密后的文件超出大小限制".to_owned());
    }
    Ok(plaintext)
}

fn plaintext_message<'a>(vault: &VaultKey, ciphertext: &'a [u8]) -> Result<Message<'a>, String> {
    let message = Message::from_reader(BufReader::new(Cursor::new(ciphertext)))
        .map_err(|_| "密文格式无法解析".to_owned())?
        .0;
    let ring = TheRing {
        secret_keys: vec![&vault.key],
        key_passwords: vec![&vault.password],
        decrypt_options: DecryptionOptions::new().enable_gnupg_aead(),
        ..Default::default()
    };
    let (mut message, _ring_result) = message
        .decrypt_the_ring(ring, true)
        .map_err(|_| "解密失败，密钥口令可能不正确，或该条目加密给了其他收件人".to_owned())?;
    while message.is_compressed() {
        message = message
            .decompress()
            .map_err(|_| "密文使用了不支持的压缩算法".to_owned())?;
    }
    Ok(message)
}

/// 按 manifest 下发的收件人加密，产出标准 OpenPGP 密文（与 gpg/pass 互操作）。
/// 收件人以指纹、密钥 ID 或邮箱形式匹配本私钥；匹配不到任何收件人时报错。
pub(crate) fn encrypt(
    vault: &VaultKey,
    recipients: &[String],
    plaintext: &str,
) -> Result<Vec<u8>, String> {
    let targets = encryption_targets(&vault.key);
    if targets.is_empty() {
        return Err("私钥中没有可用于加密的密钥".to_owned());
    }
    if let Some(missed) = recipients
        .iter()
        .find(|recipient| !recipient_matches(recipient, &vault.key))
    {
        return Err(format!("本机私钥与收件人 {missed} 不匹配，无法加密"));
    }
    encrypt_internal(&targets, plaintext)
}

fn encrypt_internal(targets: &[EncTarget<'_>], plaintext: &str) -> Result<Vec<u8>, String> {
    let mut rng = rand::thread_rng();
    let mut builder = MessageBuilder::from_bytes("", plaintext.as_bytes().to_vec())
        .seipd_v1(&mut rng, SymmetricKeyAlgorithm::AES256);
    for target in targets {
        let result = match target {
            EncTarget::Primary(key) => builder.encrypt_to_key(&mut rng, key),
            EncTarget::Sub(key) => builder.encrypt_to_key(&mut rng, key),
        };
        result.map_err(|_| "加密失败，私钥的加密部件不可用".to_owned())?;
    }
    builder
        .to_vec(&mut rng)
        .map_err(|_| "密文序列化失败".to_owned())
}

/// 收集本私钥中具备加密能力的公钥：优先带 encrypt 标志的子钥，否则回退主密钥。
fn encryption_targets(key: &SignedSecretKey) -> Vec<EncTarget<'_>> {
    let mut targets = Vec::new();
    for subkey in &key.secret_subkeys {
        let can_encrypt = subkey.signatures.iter().any(|signature| {
            let flags = signature.key_flags();
            flags.encrypt_comms() || flags.encrypt_storage()
        });
        if can_encrypt {
            targets.push(EncTarget::Sub(subkey.key.public_key()));
        }
    }
    if targets.is_empty() {
        targets.push(EncTarget::Primary(key.primary_key.public_key()));
    }
    targets
}

/// 收件人匹配：含 @ 视为邮箱（子串匹配 user id），否则视为十六进制指纹/密钥 ID 后缀。
fn recipient_matches(recipient: &str, key: &SignedSecretKey) -> bool {
    let value = recipient.trim();
    if value.is_empty() {
        return false;
    }
    if value.contains('@') {
        let needle = value.to_lowercase();
        key.details.users.iter().any(|user| {
            String::from_utf8_lossy(user.id.id())
                .to_lowercase()
                .contains(&needle)
        })
    } else {
        let hex: String = value
            .chars()
            .filter(|c| c.is_ascii_hexdigit())
            .flat_map(|c| c.to_lowercase())
            .collect();
        !hex.is_empty() && format!("{:x}", key.primary_key.fingerprint()).ends_with(&hex)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试用固定私钥（RSA 2048，带加密子钥，无口令保护），由 gpg 2.4 生成后导出。
    /// 仅用于单元测试回环，不承载任何真实机密。
    const TEST_KEY_ARMOR: &str = include_str!("testdata/test_secret_key.asc");

    #[test]
    fn unlock_decrypt_encrypt_roundtrip() {
        let vault = unlock(TEST_KEY_ARMOR, None).expect("无口令私钥应解锁成功");
        assert_eq!(vault.fingerprint.len(), 40);

        let plaintext = "hunter2\nlogin: loki\nurl: https://example.dev\n备注：中文内容\n";
        let ciphertext = encrypt(&vault, &[], plaintext).expect("加密应成功");
        // 产出的密文应能被标准 OpenPGP 解析（非 armor 二进制）。
        let message = Message::from_reader(BufReader::new(Cursor::new(&ciphertext)))
            .expect("密文应是有效 OpenPGP 消息")
            .0;
        assert!(matches!(message, Message::Encrypted { .. }));

        let decrypted = decrypt(&vault, &ciphertext).expect("解密应成功");
        assert_eq!(decrypted, plaintext);
    }

    #[test]
    fn wrong_passphrase_is_rejected() {
        // 测试私钥无口令保护：任何口令都不影响解锁（rPGP 对未加密私钥不校验口令），
        // 该分支的口令错误路径由带口令私钥在真机验证矩阵覆盖，此处验证损坏 armor 被拒。
        assert!(unlock("not-a-key", None).is_err());
        assert!(unlock("-----BEGIN PGP PRIVATE KEY BLOCK-----\n\n=aaaa\n-----END PGP PRIVATE KEY BLOCK-----", None).is_err());
    }

    #[test]
    fn recipient_matching() {
        let (key, _) = SignedSecretKey::from_armor_single(Cursor::new(TEST_KEY_ARMOR)).unwrap();
        let fingerprint = format!("{:X}", key.primary_key.fingerprint());
        let key_id = fingerprint.get(fingerprint.len() - 16..).unwrap();
        assert!(recipient_matches(&fingerprint, &key));
        assert!(recipient_matches(&fingerprint.to_lowercase(), &key));
        assert!(recipient_matches(key_id, &key));
        assert!(recipient_matches(&key_id[8..], &key)); // 短密钥 ID
        assert!(!recipient_matches("0123456789ABCDEF", &key));
        assert!(recipient_matches("loki@localhost", &key)); // 测试钥 user id 含该邮箱
        assert!(!recipient_matches("other@example.com", &key));
    }

    #[test]
    fn encrypt_rejects_unmatched_recipient() {
        let vault = unlock(TEST_KEY_ARMOR, None).unwrap();
        let error = encrypt(&vault, &["nobody@example.com".into()], "x").unwrap_err();
        assert!(error.contains("不匹配"), "{error}");
    }

    /// 与本机 gpg 二进制互操作：gpg 产出的密文本模块可解密，本模块产出的密文 gpg 可解密。
    /// 依赖本机 gpg，默认跳过：`cargo test -p loki-service-proxy gpg_binary -- --ignored`。
    #[test]
    #[ignore = "依赖本机 gpg 二进制"]
    fn gpg_binary_interop_roundtrip() {
        use std::io::Write;
        if std::process::Command::new("gpg")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let home = tempfile::tempdir().expect("临时 GNUPGHOME");
        let home_arg = home.path().to_str().unwrap().to_owned();
        let run = |args: &[&str], stdin: Option<&[u8]>| -> Vec<u8> {
            let mut child = std::process::Command::new("gpg")
                .args(["--homedir", &home_arg])
                .args([
                    "--batch",
                    "--yes",
                    "--pinentry-mode",
                    "loopback",
                    "--passphrase",
                    "",
                ])
                .args(args)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .expect("启动 gpg 应成功");
            if let Some(data) = stdin {
                child.stdin.take().unwrap().write_all(data).unwrap();
            }
            let output = child.wait_with_output().expect("等待 gpg 应成功");
            assert!(
                output.status.success(),
                "gpg {args:?} 失败：{}",
                String::from_utf8_lossy(&output.stderr)
            );
            output.stdout
        };
        run(&["--import", "-"], Some(TEST_KEY_ARMOR.as_bytes()));
        let vault = unlock(TEST_KEY_ARMOR, None).expect("测试钥应解锁");
        let recipient = vault.fingerprint.clone();

        // gpg 加密 → 本模块解密
        let from_gpg = "from-gpg\nlogin: alice\n备注：中文\n";
        let ciphertext = run(
            &[
                "--trust-model",
                "always",
                "--encrypt",
                "--recipient",
                &recipient,
            ],
            Some(from_gpg.as_bytes()),
        );
        assert_eq!(
            decrypt(&vault, &ciphertext).expect("gpg 产出的密文应可解密"),
            from_gpg
        );

        // 本模块加密 → gpg 解密
        let from_rpgp = "from-rpgp\nurl: https://example.dev\n";
        let ciphertext = encrypt(&vault, std::slice::from_ref(&recipient), from_rpgp)
            .expect("按收件人加密应成功");
        let decrypted = run(&["--decrypt", "-"], Some(&ciphertext));
        assert_eq!(String::from_utf8(decrypted).unwrap(), from_rpgp);
    }

    /// 真机矩阵覆盖的受保护私钥解锁路径：临时 gpg 造 ed25519+cv25519 带口令钥，
    /// 验证正确口令可解锁、错误口令被拒。不承载任何真实机密。
    #[test]
    #[ignore = "依赖本机 gpg 二进制"]
    fn protected_key_unlock() {
        let home = tempfile::tempdir().expect("临时 GNUPGHOME");
        let home_arg = home.path().to_str().unwrap().to_owned();
        let pass = "loki-repro-pass";
        let run = |args: &[&str]| -> Vec<u8> {
            let output = std::process::Command::new("gpg")
                .args([
                    "--homedir",
                    &home_arg,
                    "--batch",
                    "--yes",
                    "--pinentry-mode",
                    "loopback",
                    "--passphrase",
                    pass,
                ])
                .args(args)
                .output()
                .expect("启动 gpg 应成功");
            assert!(
                output.status.success(),
                "gpg {args:?} 失败：{}",
                String::from_utf8_lossy(&output.stderr)
            );
            output.stdout
        };
        // 与真机旧钥一致的保护参数：SHA1 + AES128 iter+salt
        run(&[
            "--quick-generate-key",
            "--s2k-digest-algo",
            "SHA1",
            "--s2k-cipher-algo",
            "AES128",
            "--s2k-count",
            "58720256",
            "Loki Repro <repro@localhost>",
            "ed25519",
            "cert",
            "never",
        ]);
        let listing = String::from_utf8(run(&["--list-keys", "--with-colons"])).unwrap();
        let fpr = listing
            .lines()
            .find(|line| line.starts_with("fpr:"))
            .unwrap()
            .split(':')
            .nth(9)
            .unwrap()
            .to_owned();
        run(&["--quick-add-key", &fpr, "cv25519", "encr", "never"]);
        let armor =
            String::from_utf8(run(&["--export-secret-keys", "--armor", "--", &fpr])).unwrap();
        unlock(&armor, Some(pass)).expect("受保护私钥应能以正确口令解锁");
        assert!(
            unlock(&armor, Some("wrong-pass")).is_err(),
            "错误口令应被拒"
        );
    }
}
