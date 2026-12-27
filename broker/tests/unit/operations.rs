use super::*;

#[test]
fn deployment_observation_has_a_deadline() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let result = runtime.block_on(bounded_deployment(
        std::future::pending::<std::io::Result<()>>(),
        Duration::ZERO,
    ));
    assert!(result.unwrap_err().contains("超时"));
}

#[test]
fn deployment_observation_preserves_reported_failure() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let result = runtime.block_on(bounded_deployment(
        async { Err::<(), _>(std::io::Error::other("worker failed")) },
        Duration::from_secs(1),
    ));
    assert_eq!(result, Err("worker failed".to_owned()));
}
