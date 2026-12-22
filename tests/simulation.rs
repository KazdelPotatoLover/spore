use spore::{
    competition::{simulation::Simulation, strategy::Strategy::*},
    kernel::runtime::Runtime,
};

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
