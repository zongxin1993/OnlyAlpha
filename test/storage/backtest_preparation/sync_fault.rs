//! Confirm that a visible, issued release still requires a real durability check.

use std::{
    fs,
    io::Write,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use onlyalpha_json::Value;

use super::super::{required, research_operator::Operator, unique_command};

const FAIL_SYNC: &str = r#"
#define _POSIX_C_SOURCE 200809L
#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <sys/prctl.h>
#include <sys/syscall.h>
#include <unistd.h>

/* Linux classic-BPF ABI. The tested image has libc, but no kernel headers. */
struct instruction {
    uint16_t code;
    uint8_t yes, no;
    uint32_t value;
};
struct program {
    uint16_t len;
    struct instruction *instructions;
};

int main(int argc, char *argv[]) {
    if (argc < 2) return 2;
    enum { LOAD_SYSCALL = 0x20, JUMP_EQUAL = 0x15, RETURN = 0x06 };
    enum { RETURN_ERRNO = 0x00050000, ALLOW = 0x7fff0000, FILTER_MODE = 2 };
    struct instruction instructions[] = {
        {LOAD_SYSCALL, 0, 0, 0},
        {JUMP_EQUAL, 1, 0, SYS_fsync},
        {JUMP_EQUAL, 0, 1, SYS_fdatasync},
        {RETURN, 0, 0, RETURN_ERRNO | EIO},
        {RETURN, 0, 0, ALLOW},
    };
    struct program filter = {
        .len = sizeof(instructions) / sizeof(instructions[0]),
        .instructions = instructions,
    };
    if (prctl(PR_SET_NO_NEW_PRIVS, 1UL, 0UL, 0UL, 0UL) != 0 ||
        prctl(PR_SET_SECCOMP, FILTER_MODE, &filter, 0UL, 0UL) != 0) {
        perror("install the test sync restriction");
        return 1;
    }
    if (fsync(-1) != -1 || errno != EIO || fdatasync(-1) != -1 || errno != EIO)
        return 1;
    execv(argv[1], argv + 1);
    perror("start the real Backend ELF");
    return 1;
}
"#;

pub(super) async fn rejects_unsynchronized_release(
    binary: &Path,
    actor: &str,
    request: &Value,
    observer: &mut Operator,
) {
    let pin = request["input"]["release_manifest_fingerprint"]
        .as_str()
        .unwrap();
    let root = PathBuf::from(required("ONLYALPHA_SEMANTIC_STORE_ROOT"));
    let file = root
        .join("runtime/backtest-release-manifests")
        .join(format!("{pin}.json"));
    let original = fs::read(&file).expect("检查起点必须有实际发布清单");
    let scratch = FaultLauncher::build(&root);
    let mut command = Command::new(scratch.0.join("fail-sync"));
    command.arg(binary);
    let mut impaired = Operator::spawn(&mut command, actor);
    assert_eq!(
        impaired
            .call("prepare_backtest", request)
            .await
            .unwrap_err()["code"],
        "UNAVAILABLE"
    );
    impaired.close().await;
    assert_eq!(fs::read(&file).unwrap(), original);

    assert_eq!(
        observer
            .call("observe_backtest_preparation", request)
            .await
            .unwrap()["state"],
        "NO_PREPARATION_FOR_SUBJECT"
    );
}

struct FaultLauncher(PathBuf);

impl FaultLauncher {
    fn build(root: &Path) -> Self {
        // The runner's temporary mount is noexec. Keep the launcher in its
        // own private directory on the bound, isolated test filesystem.
        let directory = root.join(format!(
            ".onlyalpha-sync-fixture-{}",
            unique_command().as_str()
        ));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&directory)
            .unwrap();
        let scratch = Self(directory);
        // This private helper narrows the existing container filter for one
        // test process. The compiler inherits no database credentials.
        let mut compiler = Command::new("/usr/bin/cc")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .args([
                "-std=c11", "-Wall", "-Wextra", "-Werror", "-x", "c", "-", "-o",
            ])
            .arg(scratch.0.join("fail-sync"))
            .stdin(Stdio::piped())
            .spawn()
            .expect("固定验收镜像未能启动故障夹具编译器");
        compiler
            .stdin
            .take()
            .unwrap()
            .write_all(FAIL_SYNC.as_bytes())
            .unwrap();
        assert!(
            compiler.wait().unwrap().success(),
            "真实文件同步故障夹具编译失败"
        );
        scratch
    }
}

impl Drop for FaultLauncher {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
