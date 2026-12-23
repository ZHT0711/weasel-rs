use std::collections::{BTreeMap, BTreeSet};

use proptest::{prelude::*, test_runner::TestCaseResult};
use weasel_ipc_core::key_pair::KeyPair;

use crate::support::{config, first_violation};

#[derive(Clone, Copy, Debug)]
enum Step {
    Down { key: u8, passed: bool },
    Up { key: u8 },
    FocusLost,
}

/// 正确的配对规则，以及对应 `suite.py` 中故意破坏的两种错误实现，用于验证 PBT 能捕获违例。
#[derive(Clone, Copy, Debug)]
enum Rule {
    Correct,
    FollowLastDown,
    AlwaysPassUp,
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let key = 0..3u8;
    let step = prop_oneof![
        6 => (key.clone(), any::<bool>()).prop_map(|(key, passed)| Step::Down { key, passed }),
        4 => key.prop_map(|key| Step::Up { key }),
        1 => Just(Step::FocusLost),
    ];
    prop::collection::vec(step, 0..200)
}

fn check(rule: Rule, steps: &[Step]) -> TestCaseResult {
    let mut pairs = KeyPair::default();
    let mut last_passed = BTreeMap::new();
    let mut held = BTreeSet::new();
    let mut host = BTreeSet::new();

    for &step in steps {
        match step {
            Step::Down { key, passed } => {
                pairs.down(key, passed);
                last_passed.insert(key, passed);
                held.insert(key);
                if passed {
                    host.insert(key);
                }
            }
            Step::Up { key } => {
                if !held.remove(&key) {
                    continue;
                }
                let correct = pairs.up(&key);
                let passed = match rule {
                    Rule::Correct => correct,
                    Rule::FollowLastDown => last_passed.get(&key) == Some(&true),
                    Rule::AlwaysPassUp => true,
                };
                if passed {
                    prop_assert!(host.remove(&key), "NoStrayUp");
                }
            }
            Step::FocusLost => {
                pairs.clear();
                held.clear();
                host.clear();
            }
        }
        prop_assert!(host.is_subset(&held), "NothingStuck");
    }
    Ok(())
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn up_is_passed_exactly_when_the_host_saw_a_down(steps in steps()) {
        check(Rule::Correct, &steps)?;
    }
}

#[test]
fn broken_rules_are_caught() {
    for (rule, property) in [
        (Rule::FollowLastDown, "NothingStuck"),
        (Rule::AlwaysPassUp, "NoStrayUp"),
    ] {
        let error = first_violation(steps(), |steps| check(rule, &steps));
        assert!(error.contains(property), "{rule:?}: {error}");
    }
}

#[test]
fn up_without_a_known_down_is_passed() {
    assert!(KeyPair::default().up(&0));
}
