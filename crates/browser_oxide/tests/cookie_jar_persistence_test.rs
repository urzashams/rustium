use browser_oxide::net::{CookieInfo, CookieJar};
use browser_oxide::stealth::presets::chrome_148_macos;
use browser_oxide::Page;
use url::Url;

#[test]
fn test_cookie_jar_export_and_restore() {
    let mut jar = CookieJar::new();
    let url = Url::parse("https://example.com/api").unwrap();

    jar.set_cookies(
        &url,
        &[
            "session=tok_123456; Domain=example.com; Path=/; Secure".to_string(),
            "prefs=dark_mode; Domain=example.com; Path=/".to_string(),
        ],
    );

    // Verify cookies are available for the URL
    let header = jar.cookies_for(&url).expect("cookies should be present");
    assert!(header.contains("session=tok_123456"));
    assert!(header.contains("prefs=dark_mode"));

    // Export all cookies
    let exported = jar.get_all_cookies();
    assert_eq!(exported.len(), 2);

    let session_cookie = exported.iter().find(|c| c.name == "session").unwrap();
    assert_eq!(session_cookie.value, "tok_123456");
    assert_eq!(session_cookie.domain, "example.com");
    assert_eq!(session_cookie.path, "/");
    assert!(session_cookie.secure);

    // Clear jar
    jar.clear_all();
    assert_eq!(jar.get_all_cookies().len(), 0);
    assert_eq!(jar.cookies_for(&url), None);

    // Restore cookies from exported vector
    jar.set_cookies_from_vec(exported);
    let restored_header = jar.cookies_for(&url).expect("cookies should be restored");
    assert!(restored_header.contains("session=tok_123456"));
    assert!(restored_header.contains("prefs=dark_mode"));
}

#[test]
fn test_cookie_jar_file_persistence() {
    let mut jar = CookieJar::new();
    let url = Url::parse("https://login.example.com/").unwrap();

    jar.set_cookie_info(CookieInfo {
        name: "auth_token".to_string(),
        value: "secret_xyz".to_string(),
        domain: "example.com".to_string(),
        path: "/".to_string(),
        secure: true,
        http_only: true,
        same_site: "Lax".to_string(),
        expires: None,
    });

    let temp_dir = std::env::temp_dir().join(format!("bo_cookie_test_{}", std::process::id()));
    let temp_file = temp_dir.join("cookies.json");

    jar.save_to_file(&temp_file)
        .expect("save_to_file should succeed");

    let loaded_jar = CookieJar::load_from_file(&temp_file).expect("load_from_file should succeed");
    let cookies = loaded_jar.get_all_cookies();
    assert_eq!(cookies.len(), 1);
    assert_eq!(cookies[0].name, "auth_token");
    assert_eq!(cookies[0].value, "secret_xyz");
    let restored_header = loaded_jar
        .cookies_for(&url)
        .expect("cookies should be queryable");
    assert!(restored_header.contains("auth_token=secret_xyz"));

    // Cleanup
    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[tokio::test]
async fn test_page_storage_state_export_restore() {
    let profile = chrome_148_macos();
    let html = r#"
        <!DOCTYPE html>
        <html>
        <body>
            <script>
                localStorage.setItem('user_key', 'alice_storage');
                sessionStorage.setItem('sess_key', 'sess_987');
            </script>
        </body>
        </html>
    "#;

    let mut page = Page::navigate_with_html(html, "https://example.com/app", profile, 1)
        .await
        .unwrap();

    let state = page
        .export_storage_state()
        .expect("export_storage_state should succeed");
    assert!(state.get("origins").is_some());
    assert!(state.get("cookies").is_some());

    let origins = state["origins"]
        .as_array()
        .expect("origins should be array");
    assert!(!origins.is_empty());
    let origin_entry = &origins[0];
    assert_eq!(origin_entry["origin"], "https://example.com");

    let ls = origin_entry["localStorage"]
        .as_array()
        .expect("localStorage should be array");
    assert!(ls
        .iter()
        .any(|pair| pair[0] == "user_key" && pair[1] == "alice_storage"));

    let ss = origin_entry["sessionStorage"]
        .as_array()
        .expect("sessionStorage should be array");
    assert!(ss
        .iter()
        .any(|pair| pair[0] == "sess_key" && pair[1] == "sess_987"));

    // Clear in page
    let _ = page.evaluate("localStorage.clear(); sessionStorage.clear();");
    let check = page
        .evaluate("localStorage.getItem('user_key') || 'empty'")
        .unwrap();
    assert_eq!(check, "empty");

    // Restore state
    page.restore_storage_state(&state)
        .expect("restore_storage_state should succeed");
    let restored_user = page.evaluate("localStorage.getItem('user_key')").unwrap();
    assert_eq!(restored_user, "alice_storage");

    let restored_sess = page.evaluate("sessionStorage.getItem('sess_key')").unwrap();
    assert_eq!(restored_sess, "sess_987");
}
