#[cfg(target_os = "linux")]
#[tokio::test]
async fn interrupt_before_descriptor() {
    crate::scenario(
        "interrupt_before_descriptor",
        interrupt::run(interrupt::Boundary::BeforeDescriptor),
    )
    .await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn interrupt_after_handshake() {
    crate::scenario(
        "interrupt_after_handshake",
        interrupt::run(interrupt::Boundary::AfterHandshake),
    )
    .await;
}
