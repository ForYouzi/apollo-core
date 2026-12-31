//! The marks of writes: whether a write got in although its answer was lost.

use apollo_layout::{Layout, WRITES_MAX};
use serde_json::{Value, json};

fn written(layout: &Layout) -> Layout {
    Layout::read(json!(layout)).unwrap()
}

#[test]
fn a_write_is_found_again_until_many_others_came() {
    let mut layout = Layout::default();
    assert!(json!(layout).get("writes").is_none(), "a layout without marks stays as it was");
    let first = layout.mark(7);
    assert_eq!(first, "0000000000000007");
    let mut refused = layout.clone();
    let lost = refused.mark(8);
    for others in 1..WRITES_MAX {
        layout.mark(100 + others as u64);
        layout = written(&layout);
        assert!(layout.has_mark(&first), "after {others} others");
        assert!(!layout.has_mark(&lost));
    }
    layout.mark(999);
    assert!(!layout.has_mark(&first));
    assert_eq!(layout.writes.as_array().unwrap().len(), WRITES_MAX);
}

/// A later format can put something else there.
#[test]
fn what_is_no_mark_stays() {
    let odd = [json!({"by": "someone"}), json!("0123456789ABCDEF"), json!("short"), json!(5)];
    let mut layout = Layout::read(json!({"schema": 1, "writes": odd})).unwrap();
    for random in 0..100 {
        layout.mark(random);
    }
    let writes = written(&layout).writes;
    let kept: Vec<&Value> = writes.as_array().unwrap().iter().filter(|entry| odd.contains(entry)).collect();
    assert_eq!(kept, odd.iter().collect::<Vec<_>>());
    assert_eq!(writes.as_array().unwrap().len(), WRITES_MAX + odd.len());

    let mut layout = Layout::read(json!({"schema": 1, "writes": {"last": "x"}})).unwrap();
    let mark = layout.mark(1);
    assert!(!layout.has_mark(&mark));
    assert_eq!(layout.writes, json!({"last": "x"}));
}
