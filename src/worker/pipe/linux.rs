//! 计算进程在首帧前核实 Linux 父进程、实际映像和专用描述符。
use std::io;

pub(super) fn verify_parent_and_pipes() -> io::Result<()> {
    use rustix::fs::{OFlags, fcntl_getfl, fstat};
    use rustix::process::{
        Signal, getppid, parent_process_death_signal, set_parent_process_death_signal,
    };
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    use std::{fs, path::Path};
    let invalid = || io::Error::from(io::ErrorKind::InvalidData);
    let parent = getppid().ok_or_else(invalid)?;
    set_parent_process_death_signal(Some(Signal::KILL))?;
    let executable = fs::metadata("/proc/self/exe")?;
    let host = fs::metadata(format!("/proc/{}/exe", parent.as_raw_nonzero()))?;
    let input = fstat(io::stdin())?;
    let output = fstat(io::stdout())?;
    let error = fs::metadata("/proc/self/fd/2")?;
    let null = fs::symlink_metadata("/dev/null")?;
    let access = OFlags::RWMODE | OFlags::NONBLOCK;
    if parent_process_death_signal()? != Some(Signal::KILL)
        || std::env::current_dir()? != Path::new("/")
        || (executable.dev(), executable.ino()) != (host.dev(), host.ino())
        || (input.st_dev, input.st_ino) == (output.st_dev, output.st_ino)
        || fs::read_link("/proc/self/fd/0")? != Path::new(&format!("pipe:[{}]", input.st_ino))
        || fs::read_link("/proc/self/fd/1")? != Path::new(&format!("pipe:[{}]", output.st_ino))
        || fcntl_getfl(io::stdin())? & access != OFlags::RDONLY
        || fcntl_getfl(io::stdout())? & access != OFlags::WRONLY
        || fcntl_getfl(io::stderr())? & access != OFlags::WRONLY
        || !null.file_type().is_char_device()
        || (null.dev(), null.ino(), null.rdev()) != (error.dev(), error.ino(), error.rdev())
        || getppid() != Some(parent)
    {
        return Err(invalid());
    }
    // Drop the iterator before checking descriptors so its own fd is gone.
    let paths = fs::read_dir("/proc/self/fd")?
        .map(|entry| entry.map(|item| item.path()))
        .collect::<Result<Vec<_>, _>>()?;
    for path in paths {
        let fd = path
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| s.parse::<usize>().ok())
            .ok_or_else(invalid)?;
        if fd > 2 && !matches!(fs::read_link(path),Err(e) if e.kind()==io::ErrorKind::NotFound) {
            return Err(invalid());
        }
    }
    Ok(())
}
