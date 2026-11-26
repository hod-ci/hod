use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use kiln_store::OrgId;
use secrecy::ExposeSecret;
use uuid::Uuid;

use super::*;

fn key(byte: u8) -> Arc<dyn KeyWrap> {
    Arc::new(FileKey::new(&[byte; 32]))
}

fn ring(primary: u8, old: &[u8]) -> Keyring {
    Keyring::new(key(primary), old.iter().map(|b| key(*b)).collect()).unwrap()
}

fn ctx(org: Uuid, project: Option<Uuid>, name: &str, version: i32) -> SecretContext<'_> {
    SecretContext {
        org: OrgId::for_tests(org),
        project,
        name,
        version,
    }
}

const VALUE: &[u8] = b"npm_0123456789abcdefghijklmnopqrstuvwxyz";

#[tokio::test]
async fn values_round_trip_and_hold_no_plaintext() {
    let keys = ring(1, &[]);
    let (org, project) = (Uuid::now_v7(), Uuid::now_v7());
    let c = ctx(org, Some(project), "NPM_TOKEN", 1);
    let sealed = keys.seal(c, VALUE).await.unwrap();
    assert_eq!(sealed.format, FORMAT);
    assert_eq!(sealed.kek_id, keys.primary_id());
    // Nonce, value and tag; nonce, 32-byte key and tag.
    assert_eq!(sealed.ciphertext.len(), 12 + VALUE.len() + 16);
    assert_eq!(sealed.wrapped_key.len(), 12 + 32 + 16);
    for part in [&sealed.ciphertext, &sealed.wrapped_key] {
        assert!(!part.windows(8).any(|w| VALUE.windows(8).any(|v| v == w)));
    }
    assert_eq!(keys.open(c, &sealed).await.unwrap().expose_secret(), VALUE);
    // A fresh data key and nonce every time.
    let again = keys.seal(c, VALUE).await.unwrap();
    assert_ne!(again.ciphertext, sealed.ciphertext);
    assert_ne!(again.wrapped_key, sealed.wrapped_key);
    // Empty values seal too (the API refuses them before this).
    let empty = keys.seal(c, b"").await.unwrap();
    assert!(
        keys.open(c, &empty)
            .await
            .unwrap()
            .expose_secret()
            .is_empty()
    );
}

#[tokio::test]
async fn a_value_opens_only_for_its_own_context() {
    let keys = ring(1, &[]);
    let (org, project) = (Uuid::now_v7(), Uuid::now_v7());
    let sealed = keys
        .seal(ctx(org, Some(project), "TOKEN", 3), VALUE)
        .await
        .unwrap();
    let other = Uuid::now_v7();
    for wrong in [
        ctx(other, Some(project), "TOKEN", 3),
        ctx(org, Some(other), "TOKEN", 3),
        ctx(org, None, "TOKEN", 3),
        ctx(org, Some(project), "TOKEN2", 3),
        ctx(org, Some(project), "TOKE", 3),
        ctx(org, Some(project), "TOKEN", 2),
    ] {
        assert_eq!(
            keys.open(wrong, &sealed).await.err(),
            Some(CryptoError::Open),
            "{wrong:?}"
        );
    }
    // An org-wide secret's context differs from a project's with a nil ID.
    let org_wide = keys.seal(ctx(org, None, "TOKEN", 1), VALUE).await.unwrap();
    assert!(
        keys.open(ctx(org, Some(Uuid::nil()), "TOKEN", 1), &org_wide)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn tampering_and_wrong_keys_fail() {
    let keys = ring(1, &[]);
    let c = ctx(Uuid::now_v7(), None, "TOKEN", 1);
    let sealed = keys.seal(c, VALUE).await.unwrap();
    for i in [0, 12, sealed.ciphertext.len() - 1] {
        let mut bad = sealed.clone();
        bad.ciphertext[i] ^= 1;
        assert_eq!(keys.open(c, &bad).await.err(), Some(CryptoError::Open));
    }
    let mut bad = sealed.clone();
    bad.wrapped_key[20] ^= 1;
    assert_eq!(keys.open(c, &bad).await.err(), Some(CryptoError::Open));
    let mut bad = sealed.clone();
    bad.ciphertext.truncate(5);
    assert_eq!(keys.open(c, &bad).await.err(), Some(CryptoError::Open));
    let mut bad = sealed.clone();
    bad.format = 2;
    assert_eq!(
        keys.open(c, &bad).await.err(),
        Some(CryptoError::UnknownFormat(2))
    );
    // Another keyring doesn't know the key.
    let other = ring(2, &[]);
    assert_eq!(
        other.open(c, &sealed).await.err(),
        Some(CryptoError::UnknownKey(sealed.kek_id.clone()))
    );
    // A key relabelled with another key's ID still fails: the wrap is bound
    // to the ID.
    let both = ring(2, &[1]);
    let mut relabelled = sealed.clone();
    relabelled.kek_id = both.primary_id().to_string();
    assert_eq!(
        both.open(c, &relabelled).await.err(),
        Some(CryptoError::Open)
    );
}

#[tokio::test]
async fn rewrapping_moves_data_keys_to_the_primary() {
    let old = ring(1, &[]);
    let c = ctx(Uuid::now_v7(), Some(Uuid::now_v7()), "TOKEN", 4);
    let sealed = old.seal(c, VALUE).await.unwrap();
    let new = ring(2, &[1]);
    assert!(new.knows(&sealed.kek_id));
    assert_eq!(new.old_ids(), [old.primary_id()]);
    // The old key still opens it.
    assert_eq!(new.open(c, &sealed).await.unwrap().expose_secret(), VALUE);
    let (kek_id, wrapped_key) = new.rewrap(c, &sealed).await.unwrap();
    assert_eq!(kek_id, new.primary_id());
    let rewrapped = Sealed {
        kek_id,
        wrapped_key,
        ..sealed.clone()
    };
    // The value isn't re-encrypted, and opens without the old key.
    assert_eq!(rewrapped.ciphertext, sealed.ciphertext);
    let only_new = ring(2, &[]);
    assert_eq!(
        only_new.open(c, &rewrapped).await.unwrap().expose_secret(),
        VALUE
    );
    // The same key twice is refused.
    assert!(Keyring::new(key(1), vec![key(1)]).is_err());
}

#[test]
fn kek_ids_are_stable_and_distinct() {
    assert_eq!(keyfile::kek_id(&[0; 32]), keyfile::kek_id(&[0; 32]));
    assert_ne!(keyfile::kek_id(&[0; 32]), keyfile::kek_id(&[1; 32]));
    assert_eq!(keyfile::kek_id(&[0; 32]).len(), 16);
    // Pinned, so a change to how IDs are made is noticed: stored rows name
    // their key by it.
    assert_eq!(keyfile::kek_id(&[7; 32]), "4e61f6816ed590f8");
}

fn scratch() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("kiln-keyfile-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn key_files_are_generated_private_and_never_replaced() {
    let dir = scratch();
    let path = dir.join("secrets.key");
    let id = keyfile::generate(&path).unwrap();
    let meta = std::fs::metadata(&path).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text.len(), 45, "{text:?}");
    assert!(text.ends_with('\n'));
    assert_eq!(keyfile::read(&path).unwrap().id(), id);
    let err = keyfile::generate(&path).unwrap_err();
    assert!(err.contains("never replaced"), "{err}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn bad_key_files_are_refused() {
    let dir = scratch();
    let write = |name: &str, text: &str, mode: u32| {
        let p = dir.join(name);
        std::fs::write(&p, text).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
        p
    };
    let good = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
    assert!(keyfile::read(&write("ok", good, 0o400)).is_ok());
    // No trailing newline is needed, and surrounding whitespace is fine.
    assert!(keyfile::read(&write("ws", &format!("  {good}\n\n"), 0o600)).is_ok());
    for (name, text, mode, want) in [
        ("group", good, 0o640, "readable by others (mode 640)"),
        ("world", good, 0o604, "readable by others"),
        ("short", "AAAA", 0o600, "want 32 bytes, found 3"),
        ("text", "not base64!", 0o600, "one line of base64"),
        (
            "two",
            &format!("{good}\n{good}"),
            0o600,
            "one line of base64",
        ),
    ] {
        let err = keyfile::read(&write(name, text, mode)).unwrap_err();
        assert!(err.contains(want), "{name}: {err}");
        // Never the key itself.
        assert!(!err.contains(good), "{name}: {err}");
    }
    assert!(
        keyfile::read(&dir.join("missing"))
            .unwrap_err()
            .contains("missing")
    );
    std::fs::remove_dir_all(dir).unwrap();
}
