//! Fetch pinned upstream Git repositories (`cargo xtask fetch`).

use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::process::Command;

use crate::command::workspace_root;
use crate::upstreams::{self, GitUpstream, Upstream};

pub fn run(only: Option<&str>) -> Result<(), String> {
    let root = workspace_root()?;
    let pinned = upstreams::load(&root)?;
    let base = upstreams::upstream_root(&root);
    fs::create_dir_all(&base).map_err(|error| format!("cannot create {}: {error}", base.display()))?;

    let mut fetched = 0_usize;
    for (name, upstream) in &pinned {
        if let Some(target) = only
            && target != name
        {
            continue;
        }
        let Upstream::Git(git_upstream) = upstream else {
            continue;
        };
        fetch_git(&base, git_upstream)?;
        fetched += 1;
    }

    if let Some(target) = only
        && fetched == 0
    {
        return Err(format!("no git upstream named `{target}` in upstreams.toml"));
    }

    Ok(())
}

fn fetch_git(base: &Path, upstream: &GitUpstream) -> Result<(), String> {
    let dest = base.join(&upstream.dir);
    if dest.join(".git").exists() {
        verify_commit(&dest, &upstream.commit, &upstream.name)?;
        let _ = writeln!(
            io::stdout(),
            "upstream ok name={} commit={} path={}",
            upstream.name,
            upstream.commit,
            dest.display()
        );
        return Ok(());
    }

    let _ = writeln!(io::stdout(), "==> fetching {} into {}", upstream.name, dest.display());
    let mut cmd = Command::new("git");
    if let Some(tag) = &upstream.tag {
        cmd.args(["clone", "--depth", "1", "--branch", tag.as_str(), "--no-recurse-submodules", &upstream.url])
            .arg(&dest);
        run_git(cmd, &format!("clone {} tag {tag}", upstream.name))?;
    } else {
        fs::create_dir_all(&dest).map_err(|error| format!("cannot create {}: {error}", dest.display()))?;
        run_git(git_in(&dest, &["init", "--quiet"]), "git init")?;
        run_git(git_in(&dest, &["remote", "add", "origin", &upstream.url]), "git remote add")?;
        run_git(
            git_in(&dest, &["fetch", "--depth", "1", "origin", &upstream.commit]),
            &format!("fetch {} commit {}", upstream.name, upstream.commit),
        )?;
        run_git(git_in(&dest, &["checkout", "--quiet", "FETCH_HEAD"]), "git checkout FETCH_HEAD")?;
    }

    verify_commit(&dest, &upstream.commit, &upstream.name)?;
    let _ = writeln!(
        io::stdout(),
        "upstream fetched name={} commit={} path={}",
        upstream.name,
        upstream.commit,
        dest.display()
    );
    Ok(())
}

fn verify_commit(repo: &Path, expected: &str, name: &str) -> Result<(), String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", &format!("{expected}^{{commit}}")])
        .output()
        .map_err(|error| format!("failed to run git rev-parse in {}: {error}", repo.display()))?;
    if !output.status.success() {
        return Err(format!("upstream `{name}` at {} does not contain pinned commit {expected}", repo.display()));
    }
    let resolved = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if resolved != expected {
        return Err(format!("upstream `{name}` resolved {expected} to {resolved} in {}", repo.display()));
    }
    Ok(())
}

fn git_in(dir: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir).args(args);
    cmd
}

fn run_git(mut cmd: Command, label: &str) -> Result<(), String> {
    let status = cmd.status().map_err(|error| format!("{label}: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{label} exited with status {status}"))
    }
}
