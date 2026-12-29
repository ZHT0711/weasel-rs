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

#[test]
fn apply_status_records_in_progress_terminal_and_busy_states() {
    set_apply_status(101, ApplyState::InProgress, "");
    let status = apply_status();
    assert_eq!(status.stamp, 101);
    assert_eq!(status.state(), ApplyState::InProgress);
    assert!(status.message.is_empty());

    record_apply_outcome(101, &OperationOutcome::Success);
    let status = apply_status();
    assert_eq!(status.stamp, 101);
    assert_eq!(status.state(), ApplyState::Succeeded);
    assert!(status.message.is_empty());

    record_apply_outcome(
        102,
        &OperationOutcome::OfferDeploy(PathBuf::from(r"D:\Rime")),
    );
    let status = apply_status();
    assert_eq!(status.stamp, 102);
    assert_eq!(status.state(), ApplyState::OfferDeploy);

    record_apply_outcome(103, &OperationOutcome::error("directory locked"));
    let status = apply_status();
    assert_eq!(status.stamp, 103);
    assert_eq!(status.state(), ApplyState::Failed);
    assert_eq!(status.message, "directory locked");

    record_rejected_busy(0);
    assert_eq!(apply_status().stamp, 103);

    record_rejected_busy(104);
    let status = apply_status();
    assert_eq!(status.stamp, 104);
    assert_eq!(status.state(), ApplyState::RejectedBusy);
    assert!(!status.message.is_empty());
}
