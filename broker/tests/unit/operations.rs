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
fn sync_timeout_reaps_the_worker_before_returning() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        // 用等待输入的 shell 模拟卡住的工作进程，不访问真实服务或用户数据。
        let mut child = tokio::process::Command::new(std::env::var_os("COMSPEC").unwrap())
            .args(["/D", "/Q", "/C", "set /p line="])
            .creation_flags(CREATE_NO_WINDOW as u32)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let _writer = child.stdin.take().unwrap();
        let error = wait_for_sync(&mut child, Duration::ZERO).await.unwrap_err();
        assert!(error.contains("已终止"));
        assert!(child.try_wait().unwrap().is_some());
    });
}
