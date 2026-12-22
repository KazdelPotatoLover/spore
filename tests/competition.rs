use spore::competition::adapter::FakeCompetition;

fn platform() -> FakeCompetition {
    serde_json::from_str(include_str!("fixtures/contest.json")).unwrap()
}

#[test]
fn ready_work_does_not_wait_for_all_assessments() {
    use spore::competition::strategy::{Stage::*, Strategy::*};
    let p = platform();
    let paper = p.paper();
    let ready = Ready { since: 0 };
    let mut stages = [ready, Assessing, Assessing];
    assert_eq!(Dynamic.next(paper, &stages, 0), Some(0));
    stages = [ready; 3];
    assert_eq!(Ordered.next(paper, &stages, 1), Some(0));
    assert_eq!(Dynamic.next(paper, &stages, 1), Some(1));
    for t in 0..10000 {
        stages[0] = if t % 2 == 0 { Stalled } else { ready };
        assert_eq!(Dynamic.next(paper, &stages, 2), Some(1));
    }
    stages[1] = Submitted(0);
    assert_eq!(Dynamic.next(paper, &stages, 49), Some(2));
    assert_eq!(Dynamic.next(paper, &stages, 50), None);
    assert_eq!(Ordered.next(paper, &stages, 50), None);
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

#[test]
fn official_net_then_last_correct_time_breaks_ties() {
    use spore::competition::submission::Score;
    let mut scores = [(700, 45), (700, 40), (710, 50)].map(|(net, t)| Score {
        net,
        last_correct_ms: Some(t * 60_000),
    });
    scores.sort_by_key(Score::rank_key);
    assert_eq!(
        scores.map(|s| s.last_correct_ms.unwrap() / 60_000),
        [50, 40, 45]
    );
    let mut p = platform();
    p.buy_hint("A", Some(100), 0).unwrap();
    let id = p.submit("B", "first", "42", 20).unwrap();
    assert!(p.score(34).last_correct_ms.is_none());
    for _ in 0..2 {
        assert!(p.judgment(id, 35).unwrap().correct);
    }
    p.submit("B", "again", "42", 40).unwrap();
    p.submit("C", "wrong", "0", 49).unwrap();
    assert_eq!(
        p.score(64),
        Score {
            net: 0,
            last_correct_ms: Some(20)
        }
    );
}
