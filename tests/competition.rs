use spore::competition::adapter::FakeCompetition;

fn platform() -> FakeCompetition {
    serde_json::from_str(include_str!("fixtures/contest.json")).unwrap()
}

#[test]
fn all_questions_are_visible_but_scores_wait_for_the_judge() {
    let mut p = platform();
    let questions = &p.paper().questions;
    assert_eq!(questions.len(), 3);
    assert_eq!(questions[2].difficulty, None);
    assert_ne!(questions[0].points, questions[1].points);
    let first = p.submit("B", "x", "0", 1).unwrap();
    assert!(!p.judgment(first, 16).unwrap().correct);
    let last = p.submit("B", "y", "42", 49).unwrap();
    assert_eq!(p.submit("B", "y", "42", 49), Some(last));
    assert!(p.submit("C", "z", "18", 50).is_none());
    assert!(p.judgment(last, 50).is_none());
    assert_eq!(p.net(50), 0);
    assert!(p.judgment(last, 64).unwrap().correct);
    assert_eq!(p.net(64), 100);
}

#[test]
fn hint_requires_price_and_budget_and_is_charged_once() {
    let mut p = platform();
    assert!(p.buy_hint("A", None, 1).is_none());
    assert!(p.buy_hint("A", Some(99), 1).is_none());
    assert!(p.buy_hint("B", Some(100), 1).is_none());
    assert!(p.buy_hint("A", Some(100), 50).is_none());
    assert_eq!(p.net(1), 0);
    p.buy_hint("A", Some(100), 2).unwrap(); // 丢失响应
    assert!(p.hint("A").is_some());
    assert!(p.buy_hint("A", Some(100), 3).is_some());
    assert_eq!(p.net(3), -100);
}
