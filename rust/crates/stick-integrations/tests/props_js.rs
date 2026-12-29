//! Property: text from a page or a person can never break out of the small
//! scripts Stick runs in the browser. Every script built from made-up
//! hostile text (quotes, backslashes, closing tags, line separators, nulls)
//! must still read as one valid script that carries the text as data.
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use stick_integrations::browser::ops;

fn hostile() -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop_oneof![
            Just("\"".to_string()),
            Just("'".to_string()),
            Just("`".to_string()),
            Just("\\".to_string()),
            Just("</script>".to_string()),
            Just("${x}".to_string()),
            Just("\u{2028}".to_string()),
            Just("\u{2029}".to_string()),
            Just("\u{0}".to_string()),
            Just("\n".to_string()),
            Just("*/".to_string()),
            Just("//".to_string()),
            Just("');alert(1);//".to_string()),
            "\\PC{1,6}",
        ],
        0..8,
    )
    .prop_map(|v| v.concat())
}

#[test]
fn page_scripts_built_from_hostile_text_stay_valid() {
    let Ok(node) = which_node() else {
        eprintln!("skipped: node is not installed");
        return;
    };
    let mut runner = TestRunner::new(Config { cases: 300, ..Config::default() });
    let scripts = std::cell::RefCell::new(Vec::<String>::new());
    runner
        .run(&(hostile(), hostile()), |(a, b)| {
            scripts.borrow_mut().push(ops::fill_js(&a, &b, Some("https://example.com")));
            scripts.borrow_mut().push(ops::wait_js(&a));
            scripts.borrow_mut().push(ops::press_js(&a));
            scripts.borrow_mut().push(ops::click_label_js(&a));
            scripts.borrow_mut().push(ops::click_any_js(&[&a, &b]));
            scripts.borrow_mut().push(ops::vault_fill_js("https://example.com", &a, &b));
            scripts.borrow_mut().push(ops::wait_full_js(&a, &b, true));
            scripts.borrow_mut().push(ops::scroll_dir_js(&a));
            scripts.borrow_mut().push(ops::click_label_full_js(&a));
            scripts.borrow_mut().push(ops::click_any_text_js(&a));
            scripts.borrow_mut().push(ops::select_js(&a, &b));
            scripts.borrow_mut().push(ops::point_js(&a));
            scripts.borrow_mut().push(ops::html_drag_js(&a, &b));
            scripts.borrow_mut().push(ops::is_html_draggable_js(&a));
            scripts.borrow_mut().push(ops::fill_fields_js(
                &serde_json::json!([{"selector": a, "value": b}]),
                true,
                Some("https://example.com"),
            ));
            Ok(())
        })
        .unwrap();
    let dir = std::env::temp_dir().join(format!("stick-js-props-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let list = dir.join("scripts.json");
    std::fs::write(&list, serde_json::to_string(&*scripts.borrow()).unwrap()).unwrap();
    let check = "const vm=require('vm');const s=JSON.parse(require('fs').readFileSync(process.argv[1],'utf8'));\
        let bad=0;for(const x of s){try{new vm.Script(x)}catch(e){if(bad<3)console.log(e.message+' :: '+x.slice(0,300));bad++}}\
        console.log('bad '+bad+' of '+s.length);process.exit(bad?1:0)";
    let out = std::process::Command::new(node).arg("-e").arg(check).arg(&list).output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(out.status.success(), "{said}");
}

fn which_node() -> Result<String, ()> {
    for p in ["node", "/opt/node22/bin/node", "/usr/bin/node"] {
        if std::process::Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()) {
            return Ok(p.to_string());
        }
    }
    Err(())
}
