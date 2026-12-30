//! The OS keychain itself: tokens and keys kept by earlier builds are found
//! where they are, and today's store reads, replaces and clears them.
//!
//! These touch the real keychain of the machine they run on, so they run
//! only with `CHAPPA_TEST_KEYCHAIN=1` (CI sets it where a keychain is
//! available) and skip otherwise. Each test uses an account of its own,
//! made up for the run, and removes what it wrote.

use broker::secrets::{Keychain, SecretStore, KEYCHAIN_SERVICE};

/// The keychain library earlier builds kept tokens with.
use keyring3::Entry as EarlierEntry;

fn enabled() -> bool {
    let on = std::env::var("CHAPPA_TEST_KEYCHAIN").as_deref() == Ok("1");
    if !on {
        eprintln!("skipped: set CHAPPA_TEST_KEYCHAIN=1 to use the real keychain");
    }
    on
}

fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).expect("random bytes");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// An account no real service uses, shaped like the ones the broker makes.
fn test_account(what: &str) -> String {
    format!(
        "keychain-test-{what}-{}@https://example.invalid",
        random_hex(6)
    )
}

/// Removes what a test wrote even when an assertion fails half way.
struct Cleanup(Vec<(String, String)>);

impl Drop for Cleanup {
    fn drop(&mut self) {
        for (service, account) in &self.0 {
            if let Ok(e) = EarlierEntry::new(service, account) {
                let _ = e.delete_credential();
            }
        }
    }
}

#[test]
fn a_token_kept_by_earlier_builds_is_found_in_place() {
    if !enabled() {
        return;
    }
    let account = test_account("token");
    let _cleanup = Cleanup(vec![(KEYCHAIN_SERVICE.to_owned(), account.clone())]);
    let token = format!("tok-{}", random_hex(16));
    let earlier = EarlierEntry::new(KEYCHAIN_SERVICE, &account).expect("earlier entry");
    earlier
        .set_password(&token)
        .expect("earlier build keeps the token");

    // Today's store reads it where it is.
    assert_eq!(
        Keychain.get(&account).unwrap().as_deref(),
        Some(token.as_str())
    );

    // Setting it again replaces that same entry: no second copy is left
    // behind for the earlier layout to find.
    let replaced = format!("tok-{}", random_hex(16));
    Keychain.set(&account, &replaced).unwrap();
    assert_eq!(earlier.get_password().unwrap(), replaced);
    assert_eq!(
        Keychain.get(&account).unwrap().as_deref(),
        Some(replaced.as_str())
    );

    // Clearing it removes the one entry.
    Keychain.clear(&account).unwrap();
    assert!(matches!(
        earlier.get_password(),
        Err(keyring3::Error::NoEntry)
    ));
    assert_eq!(Keychain.get(&account).unwrap(), None);
}

#[test]
fn a_key_kept_by_earlier_builds_is_read_as_the_same_bytes() {
    if !enabled() {
        return;
    }
    let account = test_account("key");
    let _cleanup = Cleanup(vec![(KEYCHAIN_SERVICE.to_owned(), account.clone())]);
    // A DER private key's size, with bytes that are not text.
    let mut key = vec![0u8; 1200];
    getrandom::fill(&mut key).unwrap();
    key[0] = 0x30;
    key[1] = 0xff;
    let earlier = EarlierEntry::new(KEYCHAIN_SERVICE, &account).expect("earlier entry");
    earlier
        .set_secret(&key)
        .expect("earlier build keeps the key");

    assert_eq!(Keychain.get_bytes(&account).unwrap(), Some(key));
    Keychain.clear(&account).unwrap();
    assert_eq!(Keychain.get_bytes(&account).unwrap(), None);
}

#[test]
fn tokens_and_keys_round_trip_through_the_keychain() {
    if !enabled() {
        return;
    }
    let token_account = test_account("round-token");
    let key_account = test_account("round-key");
    let _cleanup = Cleanup(vec![
        (KEYCHAIN_SERVICE.to_owned(), token_account.clone()),
        (KEYCHAIN_SERVICE.to_owned(), key_account.clone()),
    ]);

    assert_eq!(Keychain.get(&token_account).unwrap(), None);
    // Clearing what is not there is not an error.
    Keychain.clear(&token_account).unwrap();

    let token = format!("tok-{}", random_hex(32));
    Keychain.set(&token_account, &token).unwrap();
    assert_eq!(
        Keychain.get(&token_account).unwrap().as_deref(),
        Some(token.as_str())
    );

    // Near the 2560-byte limit Windows sets per entry: a key kept as bytes
    // fits where the same key as text would not.
    let mut key = vec![0u8; 2400];
    getrandom::fill(&mut key).unwrap();
    Keychain.set_bytes(&key_account, &key).unwrap();
    assert_eq!(Keychain.get_bytes(&key_account).unwrap(), Some(key));

    Keychain.clear(&token_account).unwrap();
    Keychain.clear(&key_account).unwrap();
    assert_eq!(Keychain.get(&token_account).unwrap(), None);
    assert_eq!(Keychain.get_bytes(&key_account).unwrap(), None);
}

#[test]
fn clearing_a_token_leaves_other_services_entries_alone() {
    if !enabled() {
        return;
    }
    let account = test_account("other");
    let other_service = format!("chappa-ai keychain test {}", random_hex(4));
    let _cleanup = Cleanup(vec![
        (KEYCHAIN_SERVICE.to_owned(), account.clone()),
        (other_service.clone(), account.clone()),
    ]);
    let theirs = format!("theirs-{}", random_hex(8));
    let other = EarlierEntry::new(&other_service, &account).expect("other entry");
    other
        .set_password(&theirs)
        .expect("another program keeps its value");

    // Same account name, the broker's service: nothing of the broker's to
    // find, and clearing touches only the broker's own entry.
    assert_eq!(Keychain.get(&account).unwrap(), None);
    Keychain.set(&account, "ours").unwrap();
    Keychain.clear(&account).unwrap();
    assert_eq!(other.get_password().unwrap(), theirs);
}
