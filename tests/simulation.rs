use spore::{
    competition::{simulation::Simulation, strategy::Strategy::*},
    kernel::runtime::Runtime,
};

#[tokio::test]
async fn each_turn_is_durable_and_never_overwrites_a_newer_round() {
    use spore::storage::sqlite::Store;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("contest.db");
    let rt = Runtime::new(1, 1, 1, 1).unwrap();
    let mut db = Store::open(&path).unwrap();
    let mut game = Simulation::new(Dynamic);
    game.checkpoint(&mut db, "r").unwrap();
    assert!(Simulation::new(Ordered).checkpoint(&mut db, "r").is_err());
    for revision in 1..=3 {
        assert!(game.step(&rt).await.unwrap());
        game.checkpoint(&mut db, "r").unwrap();
        assert!(game.checkpoint(&mut db, "r").is_err());
        drop(db);
        db = Store::open(&path).unwrap();
        assert_eq!(db.progress("r", "simulation").unwrap().1, revision);
        game = Simulation::load(&db, "r").unwrap();
    }
    assert!(game.finished());
    assert!(!game.step(&rt).await.unwrap());
    assert_eq!(game.report().score.net, 300);
}

#[tokio::test]
async fn same_scripts_different_order() {
    let rt = Runtime::new(1, 1, 1, 1).unwrap();
    for (strategy, net, last, missing) in [(Ordered, 100, 49, 2), (Dynamic, 300, 28, 1)] {
        let mut game = Simulation::new(strategy);
        assert!(game.step(&rt).await.unwrap());
        assert_eq!(game.report().score.net, 0);
        let mut resumed: Simulation =
            serde_json::from_slice(&serde_json::to_vec(&game).unwrap()).unwrap();
        while game.step(&rt).await.unwrap() {}
        while resumed.step(&rt).await.unwrap() {}
        let result = game.report();
        assert_eq!(result, resumed.report());
        assert_eq!(
            (
                result.score.net,
                result.score.last_correct_ms,
                result.unsubmitted
            ),
            (net, Some(last), missing)
        );
        assert_eq!((result.model_calls, result.tool_calls), (4, 1));
        println!("{}", serde_json::to_string(&result).unwrap());
    }
}
