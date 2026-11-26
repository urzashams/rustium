use browser_oxide::Page;

#[tokio::test]
async fn test_set_field_value_bypasses_instance_descriptor() {
    let html = r#"<!DOCTYPE html>
<html>
<head></head>
<body>
  <form id="test-form">
    <input id="username" type="text" name="username" value="initial" />
  </form>
</body>
</html>"#;

    let mut page = Page::from_html(html, None::<browser_oxide::stealth::StealthProfile>)
        .await
        .expect("failed to load page");

    let script = r#"
        (() => {
            const input = document.getElementById('username');
            const events = [];

            input.addEventListener('input', (e) => {
                events.push({ type: 'input', value: input.value, isTrusted: e.isTrusted, phase: e.eventPhase });
            });

            input.addEventListener('change', (e) => {
                events.push({ type: 'change', value: input.value, isTrusted: e.isTrusted, phase: e.eventPhase });
            });

            // __browserOxide_setFieldValue IS exposed (it is in the baseline-always list);
            // the point of this test is that it bypasses instance-level value descriptors.
            let intercepted = false;
            Object.defineProperty(input, 'value', { configurable: true, get() { return Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').get.call(this); }, set(_) { intercepted = true; } });
            // Call the underlying prototype setter instead of the instance setter.
            globalThis.__browserOxide_setFieldValue(input, 'value', 'test');

            // Dispatch synthetic input and change events
            input.dispatchEvent(new Event('input', { bubbles: true }));
            input.dispatchEvent(new Event('change', { bubbles: true }));

            return JSON.stringify({events, intercepted});
        })()
    "#;

    let result = page.evaluate(script).expect("failed to evaluate script");
    let data: serde_json::Value = serde_json::from_str(&result).expect("valid json");
    assert_eq!(data["intercepted"], false);
    let list = data["events"].as_array().unwrap();
    assert_eq!(list.len(), 2, "Expected 2 events (input and change)");

    assert_eq!(list[0]["type"], "input");
    assert_eq!(list[0]["value"], "test");
    assert_eq!(list[0]["isTrusted"], false);

    assert_eq!(list[1]["type"], "change");
    assert_eq!(list[1]["value"], "test");
    assert_eq!(list[1]["isTrusted"], false);
}

#[tokio::test]
async fn test_checkbox_click_toggle_and_events() {
    let html = r#"<!DOCTYPE html>
<html>
<body>
  <form id="f">
    <input id="agree" type="checkbox" name="agree" />
  </form>
</body>
</html>"#;

    let mut page = Page::from_html(html, None::<browser_oxide::stealth::StealthProfile>)
        .await
        .expect("failed to load page");

    let script = r#"
        (() => {
            const cb = document.getElementById('agree');
            const log = [];

            cb.addEventListener('mousedown', (e) => {
                log.push({ type: 'mousedown', isTrusted: e.isTrusted, checked: cb.checked });
            });
            cb.addEventListener('mouseup', (e) => {
                log.push({ type: 'mouseup', isTrusted: e.isTrusted, checked: cb.checked });
            });
            cb.addEventListener('click', (e) => {
                log.push({ type: 'click', isTrusted: e.isTrusted, checked: cb.checked });
            });
            cb.addEventListener('input', (e) => {
                log.push({ type: 'input', isTrusted: e.isTrusted, checked: cb.checked });
            });
            cb.addEventListener('change', (e) => {
                log.push({ type: 'change', isTrusted: e.isTrusted, checked: cb.checked });
            });

            // Initial state
            const initialChecked = cb.checked;

            // First click: false -> true
            cb.click();
            const checkedAfterFirst = cb.checked;

            return JSON.stringify({
                initialChecked,
                checkedAfterFirst,
                log
            });
        })()
    "#;

    let result = page.evaluate(script).expect("failed to evaluate script");
    let data: serde_json::Value = serde_json::from_str(&result).expect("valid json");

    assert_eq!(data["initialChecked"], false);
    assert_eq!(data["checkedAfterFirst"], true);

    let log = data["log"].as_array().expect("log is array");
    // Programmatic click emits click followed by input and change.
    let types: Vec<&str> = log.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(types, vec!["click", "input", "change"]);

    assert_eq!(log[0]["isTrusted"], false);
    assert_eq!(log[1]["isTrusted"], true);
    assert_eq!(log[2]["isTrusted"], true);
}

#[tokio::test]
async fn test_three_phase_event_propagation() {
    let html = r#"<!DOCTYPE html>
<html>
<body>
  <div id="parent">
    <button id="child">Click Me</button>
  </div>
</body>
</html>"#;

    let mut page = Page::from_html(html, None::<browser_oxide::stealth::StealthProfile>)
        .await
        .expect("failed to load page");

    let script = r#"
        (() => {
            const parent = document.getElementById('parent');
            const child = document.getElementById('child');
            const trail = [];

            // Parent capturing
            parent.addEventListener('click', (e) => {
                trail.push({ target: 'parent', capture: true, phase: e.eventPhase, isTrusted: e.isTrusted });
            }, true);

            // Child capturing (at target)
            child.addEventListener('click', (e) => {
                trail.push({ target: 'child', capture: true, phase: e.eventPhase, isTrusted: e.isTrusted });
            }, true);

            // Child bubbling (at target)
            child.addEventListener('click', (e) => {
                trail.push({ target: 'child', capture: false, phase: e.eventPhase, isTrusted: e.isTrusted });
            }, false);

            // Parent bubbling
            parent.addEventListener('click', (e) => {
                trail.push({ target: 'parent', capture: false, phase: e.eventPhase, isTrusted: e.isTrusted });
            }, false);

            child.click();

            return JSON.stringify(trail);
        })()
    "#;

    let result = page.evaluate(script).expect("failed to evaluate script");
    let trail: serde_json::Value = serde_json::from_str(&result).expect("valid json");
    let list = trail.as_array().expect("array");

    // Phase 1: Parent (Capturing, phase = 1)
    // Phase 2: Child (At target, phase = 2) - capture then bubble listener on target
    // Phase 3: Parent (Bubbling, phase = 3)
    assert_eq!(
        list.len(),
        4,
        "Expected 4 listener invocations across phases"
    );

    assert_eq!(list[0]["target"], "parent");
    assert_eq!(list[0]["capture"], true);
    assert_eq!(list[0]["phase"], 1); // CAPTURING_PHASE
    assert_eq!(list[0]["isTrusted"], false);

    assert_eq!(list[1]["target"], "child");
    assert_eq!(list[1]["capture"], true);
    assert_eq!(list[1]["phase"], 2); // AT_TARGET
    assert_eq!(list[1]["isTrusted"], false);

    assert_eq!(list[2]["target"], "child");
    assert_eq!(list[2]["capture"], false);
    assert_eq!(list[2]["phase"], 2); // AT_TARGET
    assert_eq!(list[2]["isTrusted"], false);

    assert_eq!(list[3]["target"], "parent");
    assert_eq!(list[3]["capture"], false);
    assert_eq!(list[3]["phase"], 3); // BUBBLING_PHASE
    assert_eq!(list[3]["isTrusted"], false);
}

#[tokio::test]
async fn test_synthetic_typing_events_do_not_change_value() {
    let html = r#"<!DOCTYPE html>
<html>
<body>
  <input id="txt" type="text" value="" />
</body>
</html>"#;

    let mut page = Page::from_html(html, None::<browser_oxide::stealth::StealthProfile>)
        .await
        .expect("failed to load page");

    let script = r#"
        (() => {
            const input = document.getElementById('txt');

            // Dispatch keydown for letters
            input.dispatchEvent(new KeyboardEvent('keydown', { key: 'H', bubbles: true }));
            input.dispatchEvent(new KeyboardEvent('keydown', { key: 'i', bubbles: true }));
            const valAfterHi = input.value;

            // Dispatch backspace
            input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Backspace', bubbles: true }));
            const valAfterBack = input.value;

            // Dispatch input event with data
            input.dispatchEvent(new InputEvent('input', { data: 'ello', bubbles: true }));
            const valAfterInput = input.value;

            return JSON.stringify({
                valAfterHi,
                valAfterBack,
                valAfterInput
            });
        })()
    "#;

    let result = page.evaluate(script).expect("failed to evaluate script");
    let data: serde_json::Value = serde_json::from_str(&result).expect("valid json");

    assert_eq!(data["valAfterHi"], "");
    assert_eq!(data["valAfterBack"], "");
    assert_eq!(data["valAfterInput"], "");
}
