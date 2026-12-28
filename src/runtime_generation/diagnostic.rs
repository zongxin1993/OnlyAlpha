//! 诊断映像只收窄已安装 Generation 的权限。授权来自原准备、受理和 Claim。
use super::{CommandId, Error, Result, RunCommandKind, exact_fields, hash, identity, text, uuid4};
use crate::storage::{backtest_run_id, research_run_id};
use onlyalpha_json::{Value, encode_record, parse_record};
use std::collections::BTreeSet;

pub(crate) const ENABLED: bool = cfg!(any(
    feature = "worker-launch-diagnostic",
    feature = "worker-completion-diagnostic"
));
// 单映像仅用于预先分配的本机隔离库。构建后不能通过进程环境切换用途。
pub(crate) const DEVELOPMENT_STORE: Option<&str> =
    option_env!("ONLYALPHA_NATIVE_BUILD_DEVELOPMENT_STORE");

pub(crate) fn database_allowed(database: &str) -> bool {
    DEVELOPMENT_STORE
        .is_none_or(|id| uuid4(id) && database == format!("oa61m_{}_test", id.replace('-', "")))
}

const LIMIT: usize = 4096;
const RAW: Option<&str> = option_env!("ONLYALPHA_NATIVE_BUILD_DIAGNOSTIC_SCOPE");
const PROFILE: Option<&str> = option_env!("ONLYALPHA_NATIVE_BUILD_PROFILE");
const LAUNCH: &str = "worker-launch-diagnostic";
const COMPLETION: &str = "worker-completion-diagnostic";

struct Job {
    preparation: String,
    command: CommandId,
    run: String,
    #[cfg(feature = "worker-launch-diagnostic")]
    role: String,
}

struct Scope {
    namespace: String,
    actor: String,
    kind: RunCommandKind,
    jobs: Vec<Job>,
}

fn definition() -> (
    &'static str,
    &'static str,
    RunCommandKind,
    &'static [&'static str],
) {
    if cfg!(feature = "worker-launch-diagnostic") {
        (
            LAUNCH,
            "launch",
            RunCommandKind::Research,
            &["D", "A", "B", "C"],
        )
    } else {
        (
            COMPLETION,
            "completion",
            RunCommandKind::Backtest,
            &["limit", "mismatch"],
        )
    }
}

fn parse() -> Result<Scope> {
    let raw = RAW.filter(|_| ENABLED).ok_or(Error::UnprovenBuild)?;
    let v = parse_record(raw.as_bytes(), LIMIT).map_err(|_| Error::UnprovenBuild)?;
    exact_fields(
        &v,
        &[
            "version",
            "feature",
            "allocation",
            "purpose",
            "semantic_store_id",
            "actor",
            "kind",
            "jobs",
        ],
    )?;
    let (feature, purpose, kind, roles) = definition();
    let actor = text(&v, "actor")?;
    let namespace = text(&v, "semantic_store_id")?;
    let jobs = v["jobs"].as_array().ok_or(Error::UnprovenBuild)?;
    if encode_record(&v, LIMIT).map_err(|_| Error::UnprovenBuild)? != raw.as_bytes()
        || v["version"] != 1
        || v["feature"] != feature
        || v["purpose"] != purpose
        || !identity(text(&v, "allocation")?)
        || !uuid4(namespace)
        || actor != "onlyalpha-storage-operator"
        || v["kind"] != super::work_reason(kind).to_ascii_uppercase()
        || roles.len() != jobs.len()
    {
        return Err(Error::UnprovenBuild);
    }
    let mut ids = BTreeSet::from([namespace.to_owned()]);
    let mut approved = Vec::new();
    for (job, &role) in jobs.iter().zip(roles) {
        exact_fields(
            job,
            &["role", "preparation_command_id", "command_id", "action"],
        )?;
        let action = match role {
            "B" => "ENOTDIR_FIRST_SLOT_1",
            "limit" | "mismatch" => "COMPLETION_BYTES_65536",
            _ => "NORMAL",
        };
        let preparation = text(job, "preparation_command_id")?;
        let command =
            CommandId::parse(text(job, "command_id")?).map_err(|_| Error::UnprovenBuild)?;
        let run = match kind {
            RunCommandKind::Research => research_run_id(&command),
            RunCommandKind::Backtest => backtest_run_id(&command),
        };
        if job["role"] != role
            || job["action"] != action
            || !uuid4(preparation)
            || !uuid4(&run)
            || !ids.insert(preparation.to_owned())
            || !ids.insert(command.as_str().to_owned())
            || !ids.insert(run.clone())
        {
            return Err(Error::UnprovenBuild);
        }
        approved.push(Job {
            preparation: preparation.into(),
            command,
            run,
            #[cfg(feature = "worker-launch-diagnostic")]
            role: role.into(),
        });
    }
    Ok(Scope {
        namespace: namespace.into(),
        actor: actor.into(),
        kind,
        jobs: approved,
    })
}

pub(super) fn profile(symbols: bool) -> Result<String> {
    let prefix = if let Some(id) = DEVELOPMENT_STORE {
        if ENABLED || RAW.is_some() || symbols || !uuid4(id) {
            return Err(Error::UnprovenBuild);
        }
        format!("dev-single-{id}")
    } else if ENABLED {
        parse()?;
        format!(
            "diag-{}-v1-{}",
            definition().1,
            hash(RAW.ok_or(Error::UnprovenBuild)?.as_bytes())
        )
    } else {
        if RAW.is_some() {
            return Err(Error::UnprovenBuild);
        }
        "release".to_owned()
    };
    Ok(format!(
        "{prefix}-strip-{}",
        if symbols { "symbols" } else { "none" }
    ))
}

pub(super) fn verify_scope(raw: Option<&str>) -> Result<()> {
    if raw != RAW || raw.is_some() != ENABLED {
        return Err(Error::UnprovenBuild);
    }
    Ok(())
}

pub(super) fn arguments(raw: Option<&str>, graph: &[u8]) -> Result<String> {
    verify_scope(raw)?;
    let graph = std::str::from_utf8(graph).map_err(|_| Error::UnprovenBuild)?;
    if !ENABLED {
        if graph.contains("-diagnostic") {
            return Err(Error::UnprovenBuild);
        }
        return Ok(String::new());
    }
    let feature = definition().0;
    // 诊断闭包由 cargo tree --format '{p}|{f}' 产生。根与 Runtime 必须精确匹配。
    const ROOT: &str = concat!("onlyalpha v", env!("CARGO_PKG_VERSION"), " (/source)");
    const RUNTIME: &str = concat!(
        "onlyalpha-runtime v",
        env!("CARGO_PKG_VERSION"),
        " (/source/crates/runtime)"
    );
    if !graph.ends_with('\n') || graph.contains('\r') {
        return Err(Error::UnprovenBuild);
    }
    let mut runtime = false;
    for (i, line) in graph.lines().enumerate() {
        let (package, features) = line.split_once('|').ok_or(Error::UnprovenBuild)?;
        if package.is_empty() || features.contains('|') {
            return Err(Error::UnprovenBuild);
        }
        if i == 0 {
            if package != ROOT || features != feature {
                return Err(Error::UnprovenBuild);
            }
        } else if package.starts_with("onlyalpha-runtime ")
            || package.ends_with(" (/source/crates/runtime)")
        {
            let expected = if feature == COMPLETION {
                "completion-diagnostic"
            } else {
                ""
            };
            let enabled = if runtime {
                features.strip_suffix(" (*)").ok_or(Error::UnprovenBuild)?
            } else {
                features
            };
            if package != RUNTIME || enabled != expected {
                return Err(Error::UnprovenBuild);
            }
            runtime = true;
        } else if package.starts_with("onlyalpha ")
            || package.ends_with(" (/source)")
            || features.contains("-diagnostic")
        {
            return Err(Error::UnprovenBuild);
        }
    }
    if !runtime {
        return Err(Error::UnprovenBuild);
    }
    Ok(format!(" --features {feature}"))
}

pub(crate) fn namespace(namespace: &str) -> Result<()> {
    if DEVELOPMENT_STORE.is_some_and(|id| id != namespace)
        || (ENABLED && parse()?.namespace != namespace)
    {
        return Err(Error::WrongImage);
    }
    Ok(())
}

pub(crate) fn primary() -> Result<()> {
    if (ENABLED || DEVELOPMENT_STORE.is_some()) && PROFILE != Some(profile(false)?.as_str()) {
        return Err(Error::WrongImage);
    }
    Ok(())
}

pub(crate) fn backtest_issuer() -> Result<()> {
    primary()?;
    if ENABLED && definition().2 != RunCommandKind::Backtest {
        return Err(Error::WrongImage);
    }
    Ok(())
}

pub(crate) fn business(namespace: &str, owner: &str) -> Result<()> {
    if DEVELOPMENT_STORE.is_some() {
        self::namespace(namespace)?;
        primary()?;
    }
    if !ENABLED {
        return Ok(());
    }
    primary()?;
    let scope = parse()?;
    if scope.namespace != namespace || scope.actor != owner {
        return Err(Error::WorkBindingConflict);
    }
    Ok(())
}

pub(crate) fn request(
    namespace: &str,
    owner: &str,
    kind: RunCommandKind,
    preparation: &str,
    command: &CommandId,
) -> Result<()> {
    if !ENABLED {
        return Ok(());
    }
    primary()?;
    let scope = parse()?;
    if scope.namespace != namespace
        || scope.actor != owner
        || scope.kind != kind
        || !scope
            .jobs
            .iter()
            .any(|j| j.preparation == preparation && &j.command == command)
    {
        return Err(Error::WorkBindingConflict);
    }
    Ok(())
}

pub(crate) fn work(owner: &str, kind: RunCommandKind, run: &str) -> Result<()> {
    if !ENABLED {
        return Ok(());
    }
    primary()?;
    let scope = parse()?;
    if scope.actor != owner || scope.kind != kind || !scope.jobs.iter().any(|j| j.run == run) {
        return Err(Error::WorkBindingConflict);
    }
    Ok(())
}

pub(crate) enum QueueCheck<'a> {
    Observe,
    Enqueue { command: &'a CommandId },
    Execute { run: &'a CommandId },
}

/// 仅在启动诊断认领时保留 A 的发布证据，不能把完成项放回调度候选。
pub(crate) fn launch_witness(check: &QueueCheck<'_>) -> Result<Option<String>> {
    if cfg!(feature = "worker-launch-diagnostic") && matches!(check, QueueCheck::Execute { .. }) {
        // parse 已核对预分配角色顺序 D、A、B、C。
        return Ok(Some(parse()?.jobs[1].run.clone()));
    }
    Ok(None)
}

/// 准备逐笔入队，取消逐笔收尾。启动诊断新执行要求四笔齐全，
/// 完成诊断允许单独选例。两者均只能认领实际队列中第一笔待执行工作。
pub(crate) fn pending(
    rows: &[(RunCommandKind, CommandId, &str)],
    check: QueueCheck<'_>,
) -> Result<()> {
    verify_queue(&parse()?, rows, check)
}

fn verify_queue(
    scope: &Scope,
    rows: &[(RunCommandKind, CommandId, &str)],
    check: QueueCheck<'_>,
) -> Result<()> {
    let launch = scope.kind == RunCommandKind::Research;
    if launch && let QueueCheck::Execute { run } = &check {
        let next = scope
            .jobs
            .iter()
            .position(|job| job.run == run.as_str())
            .ok_or(Error::WorkBindingConflict)?;
        // D 持续占槽。A 成功原子发布后才可认领 B，B 启动失败后由原槽认领 C。
        if rows.len() != scope.jobs.len() {
            return Err(Error::WorkBindingConflict);
        }
        for (i, ((kind, id, state), job)) in rows.iter().zip(&scope.jobs).enumerate() {
            let expected = if i >= next {
                "QUEUED"
            } else if i == 1 {
                "COMPLETED"
            } else {
                "RUNNING"
            };
            if *kind != scope.kind || id.as_str() != job.run || *state != expected {
                return Err(Error::WorkBindingConflict);
            }
        }
        return Ok(());
    }
    let mut jobs = scope.jobs.iter();
    for (kind, run, state) in rows {
        if *kind != scope.kind
            || !jobs.any(|job| job.run == run.as_str())
            || !matches!(*state, "RUNNING" | "QUEUED" | "CANCEL_REQUESTED")
        {
            return Err(Error::WorkBindingConflict);
        }
    }
    match check {
        QueueCheck::Observe => {}
        QueueCheck::Enqueue { command } => {
            // 首次受理前校验拟写入的位置。原回执重读不经过此处。
            let expected = if launch {
                // 迭代器恰好消费已有队列的长度，才能证明未跳过中间作业。
                jobs.len() + rows.len() == scope.jobs.len()
                    && rows.iter().all(|(_, _, state)| *state == "QUEUED")
                    && jobs.next().is_some_and(|job| &job.command == command)
            } else {
                jobs.any(|job| &job.command == command)
            };
            if !expected {
                return Err(Error::WorkBindingConflict);
            }
        }
        QueueCheck::Execute { run } => {
            let mut waiting = rows.iter().skip_while(|(_, _, state)| *state == "RUNNING");
            if waiting
                .next()
                .is_none_or(|(_, id, state)| id != run || *state != "QUEUED")
                || waiting.any(|(_, _, state)| *state != "QUEUED")
            {
                return Err(Error::WorkBindingConflict);
            }
        }
    }
    Ok(())
}

pub(crate) fn child(scope: &Value, research: bool, validation: bool) -> Result<()> {
    if !ENABLED {
        return Ok(());
    }
    primary()?;
    let allowed = parse()?;
    let job = allowed
        .jobs
        .iter()
        .find(|j| scope["run"] == j.run)
        .ok_or(Error::WorkBindingConflict)?;
    if research != (allowed.kind == RunCommandKind::Research)
        || validation
            && (scope["namespace"] != allowed.namespace
                || scope["preparation_command_id"] != job.preparation)
        || !validation && scope["number"] != 1
    {
        return Err(Error::WorkBindingConflict);
    }
    Ok(())
}

#[cfg(feature = "worker-launch-diagnostic")]
pub(crate) fn launch_failure(claim: &crate::storage::attempt::Claim, slot: usize) -> Result<bool> {
    launch_action(
        claim.kind(),
        claim.run_id(),
        claim.command_id(),
        claim.number(),
        slot,
    )
}

#[cfg(feature = "worker-launch-diagnostic")]
pub(crate) fn launch_action(
    kind: RunCommandKind,
    run: &CommandId,
    command: &CommandId,
    number: i32,
    slot: usize,
) -> Result<bool> {
    primary()?;
    let scope = parse()?;
    let job = scope
        .jobs
        .iter()
        .find(|j| j.run == run.as_str() && &j.command == command)
        .ok_or(Error::WorkBindingConflict)?;
    if kind != scope.kind || number != 1 || slot != usize::from(job.role != "D") {
        return Err(Error::WorkBindingConflict);
    }
    Ok(job.role == "B")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_requires_the_original_queue_in_order_after_a_is_published() {
        let kind = RunCommandKind::Research;
        let jobs = ["D", "A", "B", "C"]
            .into_iter()
            .enumerate()
            .map(|(i, _role)| {
                let command =
                    CommandId::parse(&format!("00000000-0000-4000-8000-{i:012}")).unwrap();
                Job {
                    preparation: String::new(),
                    run: research_run_id(&command),
                    command,
                    #[cfg(feature = "worker-launch-diagnostic")]
                    role: _role.into(),
                }
            })
            .collect::<Vec<_>>();
        let scope = Scope {
            namespace: String::new(),
            actor: String::new(),
            kind,
            jobs,
        };
        let mut rows: Vec<_> = scope
            .jobs
            .iter()
            .map(|job| (kind, CommandId::parse(&job.run).unwrap(), "QUEUED"))
            .collect();
        let check = |rows: &[(RunCommandKind, CommandId, &str)], index: usize| {
            let run = CommandId::parse(&scope.jobs[index].run).unwrap();
            verify_queue(&scope, rows, QueueCheck::Execute { run: &run })
        };
        check(&rows, 0).unwrap();
        rows[0].2 = "RUNNING";
        check(&rows, 1).unwrap();
        rows[1].2 = "COMPLETED";
        check(&rows, 2).unwrap();
        rows[2].2 = "RUNNING";
        check(&rows, 3).unwrap();
        assert!(verify_queue(&scope, &rows, QueueCheck::Observe).is_err());
        let mut missing = rows.clone();
        missing.remove(1);
        assert!(check(&missing, 3).is_err());
        let mut reordered = rows.clone();
        reordered.swap(0, 2);
        assert!(check(&reordered, 3).is_err());
        let mut foreign = rows.clone();
        foreign[1].1 = scope.jobs[0].command.clone();
        assert!(check(&foreign, 3).is_err());
        rows[1].2 = "RUNNING";
        assert!(check(&rows, 3).is_err());
    }
}
