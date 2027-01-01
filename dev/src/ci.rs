//! CI release validation and workflow contracts.
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::fs;

fn release_identity(version: &Value, reference: &str) -> Result<()> {
    let version = version
        .as_str()
        .filter(|version| !version.is_empty() && !version.contains(['\r', '\n', '\0']))
        .context("Invalid package version")?;
    ensure!(
        reference == format!("refs/heads/release/{version}"),
        "Release branch does not match package version"
    );
    Ok(())
}

pub fn release_branch(repo: &std::path::Path) -> Result<()> {
    let manifest: Value =
        serde_json::from_slice(&fs::read(repo.join(".codex-plugin/plugin.json"))?)?;
    release_identity(&manifest["version"], &std::env::var("GITHUB_REF")?)
}

/// Setup（Velopack）の配信タグの照合。ref は `refs/tags/v<版>` に完全一致し、ref の種類は tag であること。
/// 版は先頭の 0 を持たない数字 3 つ（`v1`、`v1.2.3-rc`、`v01.2.3` などのタグでは配信しない）。
fn release_tag_identity(version: &Value, reference: &str, reference_type: &str) -> Result<()> {
    let version = version
        .as_str()
        .filter(|version| {
            let parts: Vec<&str> = version.split('.').collect();
            parts.len() == 3
                && parts.iter().all(|part| {
                    !part.is_empty()
                        && part.bytes().all(|b| b.is_ascii_digit())
                        && (*part == "0" || !part.starts_with('0'))
                })
        })
        .context("Invalid package version")?;
    ensure!(
        reference_type == "tag",
        "Publication starts only from a tag"
    );
    ensure!(
        reference == format!("refs/tags/v{version}"),
        "Release tag does not match package version"
    );
    Ok(())
}

pub fn release_tag(repo: &std::path::Path) -> Result<()> {
    let manifest: Value =
        serde_json::from_slice(&fs::read(repo.join(".codex-plugin/plugin.json"))?)?;
    release_tag_identity(
        &manifest["version"],
        &std::env::var("GITHUB_REF")?,
        &std::env::var("GITHUB_REF_TYPE")?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// ci.yml の `jobs:` 以下を、job ID（2文字インデントの `<id>:` 行）ごとのブロックに切り分ける。
    /// 各ブロックは自分の ID 行から次の job の ID 行の手前まで（直後の job の前置きコメントを含み得る）。
    /// job 単位で切り出すことで、job の追加・並べ替えがあっても検査対象を取り違えないようにする。
    fn job_blocks(workflow: &str) -> Vec<(&str, &str)> {
        let jobs = workflow.split_once("\njobs:\n").unwrap().1;
        let mut starts = Vec::new();
        let mut offset = 0;
        for line in jobs.split_inclusive('\n') {
            let id = line
                .trim_end()
                .strip_prefix("  ")
                .and_then(|rest| rest.strip_suffix(':'))
                .filter(|id| {
                    !id.is_empty()
                        && id
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                });
            if let Some(id) = id {
                starts.push((offset, id));
            }
            offset += line.len();
        }
        starts
            .iter()
            .enumerate()
            .map(|(index, &(start, id))| {
                let end = starts.get(index + 1).map_or(jobs.len(), |next| next.0);
                (id, &jobs[start..end])
            })
            .collect()
    }

    fn job<'a>(blocks: &[(&str, &'a str)], id: &str) -> &'a str {
        let matches: Vec<_> = blocks.iter().filter(|block| block.0 == id).collect();
        assert_eq!(matches.len(), 1, "job {id} must exist exactly once");
        matches[0].1
    }

    #[test]
    fn r2_credentials_and_publication_are_scoped_to_trusted_pushes() {
        let workflow = include_str!("../../.github/workflows/ci.yml");
        let blocks = job_blocks(workflow);
        let matrix = job(&blocks, "native-package");
        let publisher = job(&blocks, "publish-r2");
        let stage = matrix
            .split_once("      - name: Stage verified native archive")
            .unwrap()
            .1;
        for scope in [stage, publisher] {
            assert!(scope.contains("github.event_name == 'push'"));
            assert!(scope.contains("github.repository == '1llum1n4t1s/remnifold'"));
            assert!(scope.contains("github.workflow_ref == format('{0}/.github/workflows/ci.yml@{1}', github.repository, github.ref)"));
        }
        for line in workflow
            .lines()
            .filter(|line| line.contains("refs/heads/main"))
        {
            let line = line.trim();
            assert!(
                line == "save-if: ${{ github.ref == 'refs/heads/main' }}"
                    || line.starts_with("group: ci-${{ github.workflow }}-")
                    || line
                        .starts_with("cancel-in-progress: ${{ github.ref != 'refs/heads/main' &&"),
                "main may only select cache saving or the CI workload: {line}"
            );
        }
        for scope in [stage, publisher] {
            assert!(!scope.contains("refs/heads/main"));
        }
        assert!(!matrix.contains("environment:\n      name: ${{ github.ref == 'refs/heads/main'"));
        let scope = "startsWith(github.ref, 'refs/heads/release/')";
        assert!(
            matrix.contains(&format!("{scope} && 'r2-staging' || 'validation'")),
            "main jobs must select the secret-free validation environment"
        );
        assert!(
            stage.contains(scope),
            "main jobs must skip distribution calls"
        );
        assert!(!stage.contains("matrix.target == 'x86_64-pc-windows-msvc' &&"));
        assert!(!stage.contains("continue-on-error"));
        assert!(stage.contains("startsWith(github.ref, 'refs/heads/release/')"));
        assert!(publisher.contains("needs.native-package.result == 'success'"));
        assert!(publisher.contains("name: publish-r2"));
        assert!(publisher.contains("actions: read"));
        assert!(publisher.contains("contents: read"));
        assert!(publisher.contains("startsWith(github.ref, 'refs/heads/release/')"));
        assert!(publisher.contains("cargo xtask ci-release-branch"));
        assert!(!workflow.contains("ref_protected"));
        assert!(matrix.contains("&& 'r2-staging' || 'validation'"));
        assert!(stage.contains("CI_R2_ENVIRONMENT: r2-staging"));
        assert!(publisher.contains("environment: r2-release"));
        assert!(publisher.contains("CI_R2_ENVIRONMENT: r2-release"));
        assert!(!matrix.contains("R2_RELEASE_"));
        assert!(!matrix.contains("statuses: write"));
        assert!(!publisher.contains("R2_CI_"));
        assert_eq!(workflow.matches("statuses: write").count(), 1);
        assert!(
            publisher.contains(
                "REMNIFOLD_R2_STAGE_RECORDS: ${{ toJSON(needs.native-package.outputs) }}"
            )
        );
        assert!(
            publisher.contains("REMNIFOLD_R2_NEEDS_RESULT: ${{ needs.native-package.result }}")
        );
        assert!(stage.contains("cargo xtask r2-stage") && stage.contains("--apply"));
        assert!(publisher.contains("cargo xtask r2-publish --apply"));
    }

    #[test]
    fn publisher_needs_every_job_and_contract_jobs_hold_no_credentials() {
        let workflow = include_str!("../../.github/workflows/ci.yml");
        let blocks = job_blocks(workflow);
        let ids: Vec<&str> = blocks.iter().map(|block| block.0).collect();
        let mut unique = ids.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), ids.len(), "job IDs must be unique");
        const FAST_JOBS: [(&str, &str); 3] = [
            ("server-contracts", "ubuntu-24.04"),
            ("windows-native-contracts", "windows-latest"),
            ("windows-client-contracts", "windows-latest"),
        ];
        for id in ["native-package", "publish-r2"]
            .into_iter()
            .chain(FAST_JOBS.iter().map(|job| job.0))
        {
            assert!(ids.contains(&id), "missing job {id}");
        }
        assert_eq!(ids.len(), 5, "unexpected extra job");

        let publisher = job(&blocks, "publish-r2");
        let needs: Vec<&str> = publisher
            .split_once("\n    needs:\n")
            .expect("publish-r2 needs must be a list")
            .1
            .lines()
            .map_while(|line| line.strip_prefix("      - "))
            .collect();
        let others: Vec<&str> = ids
            .iter()
            .copied()
            .filter(|id| *id != "publish-r2")
            .collect();
        assert_eq!(
            needs.len(),
            others.len(),
            "publish-r2 needs every other job"
        );
        assert_publisher_requires_each_job(publisher, &needs, &others);

        for (id, runner) in FAST_JOBS {
            assert_fast_job_contract(job(&blocks, id), id, runner);
        }
        let server = job(&blocks, "server-contracts");
        assert!(server.contains("run: cargo xtask type-check\n"));
        assert!(server.contains("run: cargo xtask server-test "));
        assert!(server.contains("run: git diff --check\n"));
        assert!(!server.contains("cygpath") && !server.contains("node.exe"));
        let native = job(&blocks, "windows-native-contracts");
        assert!(native.contains("run: cargo xtask native-test\n"));
        assert!(!native.contains("cargo xtask client-test"));
        let client = job(&blocks, "windows-client-contracts");
        assert!(client.contains("run: cargo xtask client-test "));
        assert!(!client.contains("cargo xtask native-test"));
        assert_each_verification_command_runs_once(workflow);
    }

    fn assert_publisher_requires_each_job(publisher: &str, needs: &[&str], others: &[&str]) {
        for id in others {
            assert!(needs.contains(id), "publish-r2 must need {id}");
            assert!(
                publisher.contains(&format!("      needs.{id}.result == 'success' &&\n")),
                "publish-r2 must require {id} success"
            );
        }
    }

    fn assert_fast_job_contract(block: &str, id: &str, runner: &str) {
        assert!(block.contains(&format!("\n    name: {id}\n")));
        assert!(block.contains(&format!("\n    runs-on: {runner}\n")));
        assert!(
            !block.contains("\n    if:"),
            "{id} must run for every event without a job condition"
        );
        assert!(block.contains("\n    timeout-minutes: 90\n"));
        assert!(block.contains("\n    permissions:\n      contents: read\n    defaults:"));
        for forbidden in [
            "environment:",
            "secrets.",
            "vars.",
            "R2_",
            "matrix.",
            "strategy:",
            "statuses: write",
            "actions: read",
            "name: native-package",
            "name: publish-r2",
        ] {
            assert!(
                !block.contains(forbidden),
                "{id} must not contain {forbidden}"
            );
        }
        assert!(block.contains("remnifold-ci-$GITHUB_RUN_ID-$GITHUB_RUN_ATTEMPT-$CI_LABEL"));
        assert!(block.contains("printf 'REMNIFOLD_NODE_GUARD_READY=1\\n' >> \"$GITHUB_ENV\""));
        assert!(block.contains(
            "      - name: Verify no JavaScript runtime was invoked through PATH\n        if: always()\n"
        ));
        assert!(block.contains("remnifold-ci-paths.exe\" reports \"$CI_ROOT/validation\""));
    }

    fn assert_each_verification_command_runs_once(workflow: &str) {
        for command in [
            "cargo xtask type-check",
            "cargo xtask native-test",
            "cargo xtask server-test",
            "cargo xtask client-test",
            "cargo xtask package",
            "cargo xtask verify",
            "cargo xtask updater-test",
        ] {
            assert_eq!(workflow.matches(command).count(), 1, "{command}");
        }
    }

    /// release-velopack.yml の step を `      - name: ` ごとに切り分ける（各要素は名前の行から次の step の手前まで）。
    fn steps(block: &str) -> Vec<&str> {
        block.split("\n      - name: ").skip(1).collect()
    }

    #[test]
    fn release_velopack_starts_on_version_tags_only_after_the_gate() {
        let workflow = include_str!("../../.github/workflows/release-velopack.yml");
        let (header, _) = workflow.split_once("\njobs:\n").unwrap();
        let triggers = header.split_once("\non:\n").unwrap().1;
        assert!(triggers.contains("  push:\n    tags:\n      - 'v[0-9]+.[0-9]+.[0-9]+'\n"));
        assert!(triggers.contains("  workflow_dispatch:"));
        for forbidden in ["branches", "release/", "workflow_run", "pull_request"] {
            assert!(
                !triggers.contains(forbidden),
                "{forbidden} must not start the release"
            );
        }
        assert!(!workflow.contains("\nconcurrency:"));
        assert!(!workflow.lines().any(|line| {
            line.trim_start()
                .trim_start_matches("- ")
                .starts_with("uses:")
        }));
        assert!(!workflow.contains("refs/heads/release/"));
        assert!(!workflow.contains("ci-release-branch"));
        assert!(!workflow.contains("publish-r2\n") && !workflow.contains("wait-ci-publication"));
    }

    const VELOPACK_SCOPE: &str = "github.repository == '1llum1n4t1s/remnifold' && (github.event_name == 'push' || github.event_name == 'workflow_dispatch') && startsWith(github.ref, 'refs/tags/v')";
    const VELOPACK_WORKFLOW: &str = include_str!("../../.github/workflows/release-velopack.yml");

    #[test]
    fn release_velopack_has_the_gate_and_three_installer_jobs_in_order() {
        let blocks = job_blocks(VELOPACK_WORKFLOW);
        let ids: Vec<&str> = blocks.iter().map(|block| block.0).collect();
        assert_eq!(
            ids,
            [
                "gate",
                "windows-installer",
                "macos-installer",
                "linux-installer"
            ]
        );
    }

    #[test]
    fn release_velopack_gate_is_tag_scoped_and_holds_no_credentials() {
        let blocks = job_blocks(VELOPACK_WORKFLOW);
        let scope = VELOPACK_SCOPE;
        let gate = job(&blocks, "gate");
        assert!(gate.contains("  gate:\n    name: gate"));
        assert!(gate.contains(&format!("    if: {scope}\n")));
        assert!(gate.contains("runs-on: ubuntu-latest"));
        assert!(gate.contains("    permissions:\n      actions: read\n      contents: read\n"));
        assert!(gate.contains("run: bash scripts/velopack/wait-main-ci.sh"));
        for forbidden in [
            "environment:",
            "secrets.",
            "vars.",
            "r2-release",
            "SIGILUNE",
            "R2_",
            "APPLE_",
            "concurrency:",
            "statuses: write",
            "needs:",
        ] {
            assert!(
                !gate.contains(forbidden),
                "gate must not contain {forbidden}"
            );
        }
    }

    #[test]
    fn release_velopack_delivery_jobs_need_only_the_gate_and_check_the_tag_before_secrets() {
        let blocks = job_blocks(VELOPACK_WORKFLOW);
        for (id, group, feed) in [
            (
                "windows-installer",
                "release-velopack",
                "https://remnifold-updates.kagayoi.com/velopack/releases.win.json",
            ),
            (
                "macos-installer",
                "release-velopack-osx",
                "https://remnifold-updates.kagayoi.com/velopack/releases.osx.json",
            ),
            (
                "linux-installer",
                "release-velopack-${{ matrix.channel }}",
                "https://remnifold-updates.kagayoi.com/velopack/releases.${{ matrix.channel }}.json",
            ),
        ] {
            assert_delivery_job(job(&blocks, id), id, group, feed);
        }
    }

    fn assert_delivery_job(block: &str, id: &str, group: &str, feed: &str) {
        let scope = VELOPACK_SCOPE;
        assert!(
            block.contains("\n    needs: gate\n"),
            "{id} must need gate only"
        );
        assert!(block.contains(&format!("    if: {scope}\n")), "{id} if");
        assert!(
            block.contains("\n    environment: r2-release\n"),
            "{id} environment"
        );
        assert!(
            block.contains(&format!(
                "    concurrency:\n      group: {group}\n      cancel-in-progress: false\n"
            )),
            "{id} concurrency"
        );
        assert!(block.contains(feed), "{id} must check its published feed");
        assert!(block.contains("A newer version is already published"));
        let steps = steps(block);
        let tag_check = steps
            .iter()
            .position(|step| step.contains("cargo xtask ci-release-tag"))
            .unwrap_or_else(|| panic!("{id} must run ci-release-tag"));
        let skip = steps
            .iter()
            .position(|step| step.starts_with("Skip when this version is already published"))
            .unwrap_or_else(|| panic!("{id} must skip published versions"));
        assert!(tag_check < skip);
        assert_secret_steps_follow_the_skip(id, &steps, skip);
        let publish = steps
            .iter()
            .filter(|step| step.contains("scripts/velopack/publish-r2.ps1"))
            .count();
        assert_eq!(publish, 1, "{id} publishes once");
    }

    fn assert_secret_steps_follow_the_skip(id: &str, steps: &[&str], skip: usize) {
        for (index, step) in steps.iter().enumerate() {
            if step.contains("secrets.") {
                assert!(index > skip, "{id}: secrets before the tag check");
                assert!(
                    step.contains("if: env.PUBLISHED != 'true'"),
                    "{id}: a step with secrets must be skipped for published versions"
                );
            }
        }
    }

    #[test]
    fn release_velopack_windows_job_signs_with_sigilune_from_the_v1_tag() {
        let blocks = job_blocks(VELOPACK_WORKFLOW);
        let workflow = VELOPACK_WORKFLOW;
        let windows = job(&blocks, "windows-installer");
        assert!(windows.contains("runs-on: windows-latest"));
        assert!(windows.contains("-Channel win"));
        assert!(windows.contains("1llum1n4t1s/Sigilune.git refs/tags/v1"));
        assert!(!workflow.contains("vars.SIGILUNE_VERSION"));
        assert!(windows.contains("secrets.SIGILUNE_EMAIL"));
        assert!(windows.contains("secrets.R2_RELEASE_ACCESS_KEY_ID"));
        assert!(windows.contains("remnifold-bootstrap-*-x86_64-pc-windows-msvc.exe"));
    }

    #[test]
    fn release_velopack_macos_job_gives_apple_secrets_only_to_the_keychain_step() {
        let blocks = job_blocks(VELOPACK_WORKFLOW);
        let macos = job(&blocks, "macos-installer");
        assert!(macos.contains("runs-on: macos-latest"));
        assert!(macos.contains("test \"$(uname -s)-$(uname -m)\" = 'Darwin-arm64'"));
        assert!(
            macos.contains(
                "bash scripts/velopack/pack-macos.sh \"$work\" --sign --cargo-target-dir"
            )
        );
        assert!(!macos.contains("--pack-id") && !macos.contains("--binary"));
        assert!(macos.contains("-Channel osx"));
        assert!(macos.contains("security delete-keychain"));
        let apple_steps: Vec<&str> = steps(macos)
            .into_iter()
            .filter(|step| step.contains("secrets.APPLE_"))
            .collect();
        assert_eq!(apple_steps.len(), 1);
        assert!(apple_steps[0].starts_with("Prepare the signing keychain\n"));
    }

    #[test]
    fn release_velopack_linux_job_builds_both_architectures_without_signing_secrets() {
        let blocks = job_blocks(VELOPACK_WORKFLOW);
        let linux = job(&blocks, "linux-installer");
        assert!(linux.contains(
            "          - os: ubuntu-24.04\n            channel: linux-x64\n            machine: x86_64\n"
        ));
        assert!(linux.contains(
            "          - os: ubuntu-24.04-arm\n            channel: linux-arm64\n            machine: aarch64\n"
        ));
        assert!(linux.contains("fail-fast: false"));
        assert!(linux.contains("squashfs-tools"));
        assert!(linux.contains("bash scripts/velopack/pack-linux.sh \"$work\"\n"));
        assert!(linux.contains("[[ \"$highest\" == 2.39 ]]"));
        assert!(linux.contains("-Channel '${{ matrix.channel }}'"));
        assert!(!linux.contains("APPLE_") && !linux.contains("SIGILUNE"));
    }

    #[test]
    fn ci_workflow_holds_no_signing() {
        let ci = include_str!("../../.github/workflows/ci.yml").to_ascii_lowercase();
        assert!(!ci.contains("sigilune") && !ci.contains("authenticode"));
    }

    #[test]
    fn release_gate_script_verifies_the_tag_and_waits_for_default_branch_ci() {
        let script = include_str!("../../scripts/velopack/wait-main-ci.sh");
        assert!(script.contains("[[ \"$ref_type\" == tag ]]"));
        assert!(script.contains("^v(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)$"));
        assert!(script.contains("repos/$repository/git/ref/tags/$tag"));
        assert!(script.contains("is not a lightweight tag"));
        assert!(script.contains("repos/$repository/compare/$sha...$default_branch"));
        assert!(script.contains("workflows/ci.yml/runs"));
        assert!(script.contains("r.get(\"head_branch\") == branch"));
        assert!(script.contains("head_sha"));
        assert!(script.contains("concluded"));
        assert!(!script.contains("attempts/$run_attempt/jobs"));
        assert!(!script.contains("== \"publish-r2\""));
    }

    #[test]
    fn release_branch_must_match_manifest_version_exactly() {
        assert!(release_identity(&json!("1.0.16"), "refs/heads/release/1.0.16").is_ok());
        for reference in [
            "refs/heads/main",
            "refs/heads/release/1.0.15",
            "refs/tags/1.0.16",
            "refs/heads/release/1.0.16/suffix",
        ] {
            assert!(release_identity(&json!("1.0.16"), reference).is_err());
        }
        for version in [Value::Null, json!(16), json!(""), json!("1.0.16\n")] {
            assert!(release_identity(&version, "refs/heads/release/1.0.16").is_err());
        }
    }

    #[test]
    fn release_tag_must_match_manifest_version_exactly() {
        assert!(release_tag_identity(&json!("1.0.33"), "refs/tags/v1.0.33", "tag").is_ok());
        assert!(release_tag_identity(&json!("0.10.0"), "refs/tags/v0.10.0", "tag").is_ok());
        for reference in [
            "refs/tags/1.0.33",
            "refs/heads/v1.0.33",
            "refs/tags/v1.0.33-rc",
            "refs/tags/v1.0.32",
            "refs/tags/v1",
            "refs/heads/release/1.0.33",
            "refs/heads/main",
        ] {
            assert!(release_tag_identity(&json!("1.0.33"), reference, "tag").is_err());
        }
        assert!(release_tag_identity(&json!("1.0.33"), "refs/tags/v1.0.33", "branch").is_err());
        assert!(release_tag_identity(&json!("1.0.33"), "refs/tags/v1.0.33", "").is_err());
        for version in [
            Value::Null,
            json!(33),
            json!(""),
            json!("1.0.33\n"),
            json!("1.0"),
            json!("1.0.33-rc"),
            json!("01.0.33"),
            json!("1.0.033"),
        ] {
            let reference = format!("refs/tags/v{}", version.as_str().unwrap_or("1.0.33"));
            assert!(release_tag_identity(&version, &reference, "tag").is_err());
        }
    }

    #[test]
    fn ci_replaces_only_powershell_with_native_operations() {
        let workflow = include_str!("../../.github/workflows/ci.yml");
        assert!(!workflow.contains("pwsh") && !workflow.contains("powershell"));
        assert!(workflow.contains("shell: bash"));
        assert!(workflow.contains("remnifold-ci-paths.exe\" ensure-directory \"$root\""));
        assert!(workflow.contains("remnifold-ci-paths.exe\" reports \"$CI_ROOT/validation\""));
        assert!(workflow.contains("cargo xtask ci-release-branch"));
        assert!(!workflow.contains("shell: 'remnifold_ci.exe"));
        let install = workflow.find("rustup toolchain install 1.101.0").unwrap();
        let helper = workflow
            .find("rustup run 1.101.0 rustc --edition 2024 dev/src/ci_runner.rs")
            .unwrap();
        let configure = workflow
            .find("remnifold-ci-paths.exe\" ensure-directory")
            .unwrap();
        assert!(
            install < helper && helper < configure,
            "CI helper must use the installed pinned toolchain before isolated directory creation"
        );
    }

    /// SHA 固定で使ってよい Action（`owner/repo` と、`# vX.Y.Z` で添える版）。追加するときは、資格情報を持つ
    /// step・job に混ぜないこと、release の run で実行されないことを、下の検査が満たすように置く。
    const ALLOWED_ACTIONS: &[&str] = &["Swatinem/rust-cache"];
    const NOT_RELEASE: &str = "!startsWith(github.ref, 'refs/heads/release/')";

    /// Action を使う step なら契約を検査して true を返し、使わない step は false を返す。
    fn assert_action_step(id: &str, step: &str) -> bool {
        let uses: Vec<&str> = step
            .lines()
            .filter_map(|line| line.trim_start().strip_prefix("uses: "))
            .collect();
        if uses.is_empty() {
            return false;
        }
        assert_ne!(id, "publish-r2", "publish-r2 must not run Actions");
        assert_eq!(uses.len(), 1, "one Action per step");
        assert!(
            !step.contains("secrets."),
            "Actions must not share a step with secrets"
        );
        let (action, version) = uses[0].split_once(" # ").expect("version comment");
        assert_action_is_pinned(action, version);
        assert_action_step_skips_release(id, step);
        true
    }

    fn assert_action_is_pinned(action: &str, version: &str) {
        let (name, sha) = action.split_once('@').expect("pinned reference");
        assert!(
            ALLOWED_ACTIONS.contains(&name),
            "Action {name} is not allowlisted"
        );
        assert!(
            sha.len() == 40
                && sha
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "Action {name} must be pinned to a full commit SHA"
        );
        let semver = version.strip_prefix('v').expect("vX.Y.Z version comment");
        assert!(
            semver.split('.').count() == 3
                && semver
                    .split('.')
                    .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())),
            "Action {name} version comment must be vX.Y.Z"
        );
    }

    fn assert_action_step_skips_release(id: &str, step: &str) {
        let condition = step
            .lines()
            .find_map(|line| line.trim_start().strip_prefix("if: "))
            .expect("Action steps must be conditional");
        assert!(
            condition.contains(NOT_RELEASE),
            "Action must skip release runs"
        );
        if id == "native-package" {
            assert!(condition.contains(
                "(matrix.target == 'x86_64-pc-windows-msvc' || matrix.target == 'x86_64-unknown-linux-gnu') &&"
            ));
        }
        assert!(step.contains("save-if: ${{ github.ref == 'refs/heads/main' }}"));
        assert!(step.contains("prefix-key: v0-rust-${{ hashFiles('Cargo.toml') }}"));
    }

    #[test]
    fn ci_actions_are_allowlisted_sha_pinned_and_kept_out_of_release_credentials() {
        let workflow = include_str!("../../.github/workflows/ci.yml");
        let blocks = job_blocks(workflow);
        let pinned = blocks
            .iter()
            .flat_map(|(id, block)| steps(block).into_iter().map(move |step| (*id, step)))
            .filter(|(id, step)| assert_action_step(id, step))
            .count();
        assert_eq!(
            pinned, 4,
            "rust-cache runs in the x64 package targets and the three contract jobs"
        );
        for (id, key) in [
            ("server-contracts", "contracts-linux-x64"),
            (
                "windows-native-contracts",
                "contracts-windows-x64-long-paths",
            ),
        ] {
            assert!(job(&blocks, id).contains(&format!("          shared-key: {key}\n")));
            assert!(job(&blocks, "native-package").contains(&format!("'{key}'")));
        }
        for id in ["windows-native-contracts", "windows-client-contracts"] {
            let block = job(&blocks, id);
            let long_paths = block.find("run: fsutil 8dot3name set 1\n").unwrap();
            assert!(long_paths < block.find("rustup toolchain install").unwrap());
        }
        let package = job(&blocks, "native-package");
        for (name, shipped, light) in [("LTO", "thin", "off"), ("CODEGEN_UNITS", "1", "16")] {
            assert!(package.contains(&format!(
                "          CARGO_PROFILE_RELEASE_{name}: ${{{{ github.event_name == 'push' && '{shipped}' || '{light}' }}}}\n"
            )));
        }
        assert_eq!(
            workflow
                .matches("if [[ \"$GITHUB_REF\" != refs/heads/release/* ]]; then build=")
                .count(),
            4
        );
        assert!(
            workflow.contains("REMNIFOLD_PACKAGE_BINARY=%s/%s/release/remnifold%s\\n' \"$build\"")
        );
    }

    #[test]
    fn velopack_linux_workflow_caches_cargo_without_credentials() {
        let workflow = include_str!("../../.github/workflows/velopack-linux.yml");
        assert!(!workflow.contains("secrets.") && !workflow.contains("environment:"));
        assert!(workflow.contains("permissions:\n  contents: read\n"));
        let blocks = job_blocks(workflow);
        let cached = steps(job(&blocks, "linux"))
            .into_iter()
            .filter(|step| assert_action_step("linux", step))
            .count();
        assert_eq!(cached, 1);
        assert!(workflow.contains("'CARGO_TARGET_DIR=%s/target\\n' \"$GITHUB_WORKSPACE\""));
    }

    #[test]
    fn matrix_output_names_are_unique_and_actions_are_tracked_by_dependabot() {
        let workflow = include_str!("../../.github/workflows/ci.yml");
        for name in ["windows_x64", "macos_arm64", "linux_x64", "linux_arm64"] {
            assert_eq!(
                workflow
                    .matches(&format!(
                        "      {name}: ${{{{ steps.stage.outputs.{name} }}}}"
                    ))
                    .count(),
                1
            );
        }
        assert!(!workflow.contains("setup-node") && !workflow.contains("upload-artifact"));
        for (os, target) in [
            ("windows-latest", "x86_64-pc-windows-msvc"),
            ("macos-latest", "aarch64-apple-darwin"),
            ("ubuntu-24.04", "x86_64-unknown-linux-gnu"),
            ("ubuntu-24.04-arm", "aarch64-unknown-linux-gnu"),
        ] {
            let entry = format!("          - os: {os}\n            target: {target}\n");
            assert_eq!(
                workflow.matches(&entry).count(),
                1,
                "{target} must run on {os}"
            );
        }
        assert_eq!(workflow.matches("          - os: ").count(), 4);
        assert!(workflow.contains("      matrix:\n        # "));
        assert!(!workflow.contains("fromJSON") && !workflow.contains("{\"os\":"));
        assert!(!workflow.contains("target: x86_64-apple-darwin"));
        assert!(!workflow.contains("local-input"));
        let blocks = job_blocks(workflow);
        let matrix = job(&blocks, "native-package");
        assert!(matrix.contains(
            "\n    if: ${{ github.event_name != 'push' || startsWith(github.ref, 'refs/heads/release/') || startsWith(github.ref, 'refs/tags/v') }}\n"
        ));
        assert_eq!(
            workflow
                .matches("\n    if: ${{ github.event_name != 'push'")
                .count(),
            1,
            "only native-package carries a job-level push filter"
        );
        for name in [
            "Prepare pinned native build tools",
            "Build native consumer archive",
            "Verify final native archive before publication",
            "Exercise native plugin update and recovery",
        ] {
            let step = matrix
                .split_once(&format!("      - name: {name}\n"))
                .unwrap_or_else(|| panic!("missing step {name}"))
                .1
                .split("\n      - name: ")
                .next()
                .unwrap();
            assert!(!step.contains("if:"), "{name} must run for every target");
        }
        let stage = matrix
            .split_once("      - name: Stage verified native archive")
            .unwrap()
            .1;
        assert_eq!(stage.matches("cargo xtask r2-stage").count(), 1);
        assert!(!stage.contains("$CI_TARGET\" ==") && !stage.contains("if [["));
        let install = matrix
            .find("      - name: Install locked Rust toolchain")
            .unwrap();
        let assert_host = matrix
            .find("test \"$(rustc -vV | sed -n 's/^host: //p')\" = \"$CI_TARGET\"")
            .expect("host assertion must exist");
        let prepare = matrix
            .find("      - name: Prepare pinned native build tools")
            .unwrap();
        assert!(install < assert_host && assert_host < prepare);
        assert!(workflow.contains("absolute executable paths are not intercepted"));
        assert!(
            include_str!("../../.github/dependabot.yml")
                .contains("  - package-ecosystem: github-actions\n    directory: /\n")
        );
    }

    #[test]
    fn ci_triggers_run_version_tags_and_never_cancel_the_gate_run() {
        let workflow = include_str!("../../.github/workflows/ci.yml");
        let header = workflow.split_once("\njobs:\n").unwrap().0;
        assert!(!workflow.contains("tags-ignore"));
        assert!(header.contains("\n    tags:\n      - 'v[0-9]+.[0-9]+.[0-9]+'\n  pull_request:\n"));
        assert_eq!(
            header.matches("      - '").count(),
            2,
            "branches-ignore and one tag filter"
        );
        assert!(header.contains("    branches-ignore:\n      - 'dependabot/**'\n"));
        assert!(header.contains("\n  workflow_dispatch:\n"));
        assert!(!header.contains("schedule:"));
        let group = header
            .lines()
            .find_map(|line| line.trim().strip_prefix("group: "))
            .expect("concurrency group");
        assert!(group.contains("${{ github.event_name }}"));
        assert!(group.contains("github.sha"));
        let cancel = header
            .lines()
            .find_map(|line| line.trim().strip_prefix("cancel-in-progress: "))
            .expect("cancel-in-progress");
        for kept in [
            "github.ref != 'refs/heads/main'",
            "!startsWith(github.ref, 'refs/heads/release/')",
            "!startsWith(github.ref, 'refs/tags/')",
        ] {
            assert!(cancel.contains(kept), "{kept} must never be cancelled");
        }
    }

    fn native_commands(source: &str) -> bool {
        let compact: String = source.chars().filter(|c| !c.is_whitespace()).collect();
        compact.split("Command::new(").skip(1).all(|tail| {
            let Some(literal) = tail.strip_prefix('"') else {
                return true;
            };
            let Some((literal, _)) = literal.split_once('"') else {
                return false;
            };
            let filename = literal
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(literal)
                .trim_end_matches(".exe");
            ![
                "node", "nodejs", "npm", "npx", "pnpm", "yarn", "corepack", "wrangler",
            ]
            .contains(&filename)
        })
    }

    #[test]
    fn native_runtime_and_task_runner_have_no_literal_node_commands() -> Result<()> {
        assert!(!native_commands("Command::new(\"node\")"));
        assert!(!native_commands("Command::new(\"C:/tools/node.exe\")"));
        assert!(native_commands("Command::new(\"cargo\")"));
        let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap();
        let mut pending = vec![
            repo.join("dev/src"),
            repo.join("native/src"),
            repo.join("native/build.rs"),
        ];
        while let Some(path) = pending.pop() {
            audit_source_path(&path, &mut pending)?;
        }
        Ok(())
    }

    fn audit_source_path(
        path: &std::path::Path,
        pending: &mut Vec<std::path::PathBuf>,
    ) -> Result<()> {
        ensure!(
            !fs::symlink_metadata(path)?.file_type().is_symlink(),
            "Linked Rust source rejected by command audit"
        );
        if path.is_dir() {
            for entry in fs::read_dir(path)? {
                pending.push(entry?.path());
            }
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            ensure!(
                native_commands(&fs::read_to_string(path)?),
                "Literal JavaScript tool invocation in {}",
                path.display()
            );
        }
        Ok(())
    }
}
