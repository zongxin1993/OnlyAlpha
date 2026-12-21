#[cfg_attr(target_os = "macos", test)]
pub(super) fn memory_stop_prevents_restart() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    if env::args().next().as_deref() == Some(REFUSE) {
        use tokio::signal::unix::{SignalKind, signal};
        runtime.block_on(async {
            let mut term = signal(SignalKind::terminate()).unwrap();
            io::stderr().write_all(b"R").unwrap();
            tokio::time::timeout(crate::WAIT, term.recv())
                .await
                .unwrap()
                .unwrap();
            io::stderr().write_all(b"T").unwrap();
        });
        let mut release = [0; 6];
        io::stdin().read_exact(&mut release).unwrap();
        assert_eq!(&release, b"finish");
        return;
    }
    let root = required("OA_STOP_DIR");
    let root = Path::new(&root);
    assert_eq!(root.canonicalize().unwrap(), root);
    #[cfg(target_os = "macos")]
    assert_eq!(root.parent(), Some(Path::new("/private/tmp")));
    #[cfg(target_os = "linux")]
    assert_eq!(root.parent(), Some(Path::new("/tmp")));
    let uid = process::geteuid().as_raw();
    let meta = root.symlink_metadata().unwrap();
    assert!(meta.is_dir() && meta.uid() == uid && meta.mode() & 0o7777 == 0o700);
    let batch = required("OA_STOP_BATCH");
    onlyalpha::admission::CommandId::parse(&batch).unwrap();
    let nonce = required("OA_STOP_NONCE");
    assert_eq!(nonce.len(), 32);
    assert!(
        nonce
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    );
    let parent: i32 = required("OA_STOP_PARENT").parse().unwrap();
    assert!(parent > 1 && std::process::id() > 1);
    assert_eq!(process::getpgrp(), process::getpid());
    let mut file = fs::File::open(env::current_exe().unwrap()).unwrap();
    let mut hash = Sha256::new();
    let mut block = [0; 32768];
    loop {
        let n = file.read(&mut block).unwrap();
        if n == 0 {
            break;
        }
        hash.update(&block[..n]);
    }
    let target: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(target, required("OA_STOP_TARGET"));
    for scenario in [
        "wrong_binding",
        "late_grant",
        "queued",
        "normal",
        "front_exit",
        "broken",
        "missed",
        "paused",
        "refuse",
        "replay",
        "reconnect",
        "log_failure",
    ] {
        let path = root.join(scenario);
        let meta = path.symlink_metadata().unwrap();
        assert!(meta.file_type().is_socket() && meta.uid() == uid);
        let stream = runtime
            .block_on(tokio::net::UnixStream::connect(&path))
            .unwrap();
        let peer = stream.peer_cred().unwrap();
        assert_eq!(peer.uid(), uid);
        assert_eq!(peer.pid(), Some(parent));
        assert_eq!(process::getppid().unwrap().as_raw_pid(), parent);
        let mut channel = stream.into_std().unwrap();
        channel.set_nonblocking(false).unwrap();
        channel.set_write_timeout(Some(LIMIT)).unwrap();
        let pid = std::process::id();
        let identity = format!("{NAME} {batch} {nonce} {parent} {pid} {target} {scenario}");
        let identity: [u8; 32] = Sha256::digest(identity).into();
        channel.write_all(&identity).unwrap();
        exercise(
            Watch {
                channel,
                identity,
                sequence: 0,
                child: 0,
            },
            scenario,
        );
    }
}
