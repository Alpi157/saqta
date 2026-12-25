#![cfg(debug_assertions)]
mod common;
use common::*;
#[path = "../src/harness_ops.rs"]
mod ops;
use ops::{Batch, Op};
use proptest::{
    prelude::*,
    test_runner::{Config, FileFailurePersistence, RngSeed},
};
use std::{fs, path::Path};

fn operation() -> impl Strategy<Value = Op> {
    (
        0u8..15,
        0u8..18,
        0u8..18,
        any::<u8>(),
        proptest::collection::vec(any::<u8>(), 0..24),
    )
        .prop_map(|(kind, a, b, n, data)| Op {
            kind,
            a,
            b,
            n,
            data,
        })
}
/// The seed every ordinary run replays, so a red run points at the change
/// and not at a rare old bug a new draw happened to reach (decision 0049).
/// `PROPTEST_RNG_SEED` overrides it; the nightly workflow sets a fresh one.
/// Keep it a plain decimal literal: the harness workflow reads it.
const DEFAULT_SEED: u64 = 461468686363576967;
fn config() -> Config {
    // In proptest 1.12, Config::default() reads PROPTEST_RNG_SEED, and the
    // proptest! macro applies it again over this Config. Unset, the seed is
    // Random, and the harness replays DEFAULT_SEED instead.
    let base = Config::default();
    Config {
        cases: std::env::var("SAQTA_HARNESS_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(64),
        failure_persistence: Some(Box::new(FileFailurePersistence::Direct(
            "tests/harness.proptest-regressions",
        ))),
        rng_seed: match base.rng_seed {
            RngSeed::Random => RngSeed::Fixed(DEFAULT_SEED),
            seed => seed,
        },
        ..base
    }
}
fn seed(root: &Path) {
    fs::create_dir_all(root).unwrap();
    for i in 0..6 {
        fs::create_dir(root.join(format!("d{i}"))).unwrap();
        for j in 0..if i < 3 {
            2
        } else if i < 5 {
            1
        } else {
            0
        } {
            fs::write(
                root.join(format!("d{i}/f{j}")),
                format!("original {i} {j}\0"),
            )
            .unwrap();
        }
    }
    fs::remove_file(root.join("d2/f1")).unwrap();
    fs::hard_link(root.join("d1/f0"), root.join("d2/f1")).unwrap();
}
fn execute(s: &Sandbox, root: &Path, processes: Vec<Vec<Op>>) -> u64 {
    let batch = Batch { processes };
    fs::write(
        s.dir.join("operations.json"),
        serde_json::to_vec_pretty(&batch).unwrap(),
    )
    .unwrap();
    let mut c = s.exec(&["--", BIN, "__harness"]);
    c.arg(root);
    let out = Running::spawn(c, Some(&serde_json::to_vec(&batch).unwrap())).output();
    assert_success(&out);
    // Keep the syscall results alongside a failing fixture for diagnosis.
    fs::write(s.dir.join("results.txt"), &out.stdout).unwrap();
    last_id(s)
}
fn check_sequence(ops: Vec<Op>, splits: usize) {
    let (s, root) = capture_fixture("harness-sequence");
    seed(&root);
    let before = tree_hash(&root);
    fs::write(
        s.dir.join("case.json"),
        serde_json::to_vec_pretty(&serde_json::json!({"ops":ops,"splits":splits})).unwrap(),
    )
    .unwrap();
    let splits = splits.min(ops.len());
    let mut ids = Vec::new();
    let mut snapshots = vec![before];
    for i in 0..splits {
        let chunk = &ops[ops.len() * i / splits..ops.len() * (i + 1) / splits];
        ids.push(execute(&s, &root, vec![chunk.to_vec()]));
        snapshots.push(tree_hash(&root));
    }
    for (i, id) in ids.into_iter().enumerate().rev() {
        assert_success(&undo(&s, id));
        assert_recovery_data_only(&s);
        assert_tree(&snapshots[i], &root);
    }
}
fn versions(root: &Path) -> Vec<Vec<u8>> {
    fn walk(p: &Path, out: &mut Vec<Vec<u8>>) {
        let Ok(m) = fs::symlink_metadata(p) else {
            return;
        };
        if m.is_file() {
            out.push(fs::read(p).unwrap());
        } else if m.is_dir() {
            for e in fs::read_dir(p).unwrap() {
                walk(&e.unwrap().path(), out);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, &mut out);
    out
}
/// gc between an interruption and its resume (decision 0051): with four
/// unrelated later commands, so the newest three hide nothing, it collects
/// the earliest of them and keeps the unfinished undo's command and folders.
fn gc_around_unfinished_undo(s: &Sandbox, root: &Path, id: u64) {
    let home = std::path::PathBuf::from(&s.env[std::ffi::OsStr::new("SAQTA_HOME")]);
    let mut unrelated = Vec::new();
    for _ in 0..4 {
        assert_success(&script(s, root, "true"));
        unrelated.push(last_id(s));
    }
    let o = run(s.saqta(&["gc", "--older-than", "0s", "--json"]));
    assert_success(&o);
    let report: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert!(
        report["deferred"]
            .as_str()
            .is_some_and(|d| d.contains(&format!("undo in progress for command {id}"))),
        "{report}"
    );
    assert!(home.join(format!("cmd/{id}/undo-in-progress")).exists());
    assert!(
        fs::read_dir(home.join("q/main")).unwrap().any(|e| {
            e.unwrap()
                .file_name()
                .to_str()
                .is_some_and(|n| n.starts_with(&format!("undo-{id}-")))
        }),
        "the unfinished undo's recovery folder stays"
    );
    assert!(
        !home.join(format!("cmd/{}", unrelated[0])).exists(),
        "gc collects the earliest unrelated command: {report}"
    );
}
fn check_interrupted(ops: Vec<Op>, stop: usize) -> usize {
    let (s, root) = capture_fixture("harness-interrupted");
    seed(&root);
    let before = tree_hash(&root);
    fs::write(
        s.dir.join("case.json"),
        serde_json::to_vec_pretty(&serde_json::json!({"ops":ops,"stop":stop})).unwrap(),
    )
    .unwrap();
    let baseline = execute(&s, &root, vec![ops.clone()]);
    assert_success(&undo(&s, baseline));
    assert_recovery_data_only(&s);
    assert_tree(&before, &root);
    let uninterrupted = tree_hash(&root);
    let mut all = versions(&root);
    let id = execute(&s, &root, vec![ops]);
    all.extend(versions(&root));
    let mut c = s.saqta(&["undo", &id.to_string()]);
    c.env("SAQTA_TEST_ABORT_AFTER", stop.to_string());
    let result = run(c);
    assert_recovery_data_only(&s);
    assert!(
        result.status.success() || result.status.code() == Some(86),
        "unexpected undo failure: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let home = std::path::PathBuf::from(&s.env[std::ffi::OsStr::new("SAQTA_HOME")]);
    let mut kept = versions(&root);
    kept.extend(versions(&home.join(format!("q/main/{id}"))));
    for entry in fs::read_dir(home.join("q/main")).unwrap() {
        let entry = entry.unwrap();
        if entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.starts_with(&format!("undo-{id}-")))
        {
            kept.extend(versions(&entry.path()));
        }
    }
    for content in all {
        assert!(kept.contains(&content), "missing version: {:?}", content);
    }
    if !result.status.success() {
        gc_around_unfinished_undo(&s, &root, id);
        assert_success(&run(s.saqta(&["undo", &id.to_string(), "--resume"])));
        assert_recovery_data_only(&s);
    }
    assert_tree(&uninterrupted, &root);
    let folder = fs::read_dir(home.join("q/main"))
        .unwrap()
        .map(|e| e.unwrap())
        .find(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with(&format!("undo-{id}-")))
        })
        .unwrap();
    let state: serde_json::Value =
        serde_json::from_slice(&fs::read(folder.path().join("state.json")).unwrap()).unwrap();
    state["steps"].as_u64().unwrap() as usize
}
fn op(kind: u8, a: u8, b: u8) -> Op {
    Op {
        kind,
        a,
        b,
        n: 0,
        data: vec![],
    }
}
fn op_with_data(kind: u8, a: u8, b: u8, data: &[u8]) -> Op {
    let mut operation = op(kind, a, b);
    operation.data = data.to_vec();
    operation
}
fn check_parallel(processes: Vec<Vec<Op>>) {
    let (s, root) = capture_fixture("harness-parallel");
    for i in 0..processes.len() {
        seed(&root.join(format!("p{i}")));
    }
    let before = tree_hash(&root);
    let id = execute(&s, &root, processes);
    assert_success(&undo(&s, id));
    assert_recovery_data_only(&s);
    assert_tree(&before, &root);
}

#[test]
fn undo_exchange_after_later_undos_repair_a_child_alias() {
    let mut ops = vec![op(8, 5, 2)];
    ops.extend((0..7).map(|_| op(0, 0, 0)));
    ops.push(op(1, 8, 0));
    ops.extend((0..5).map(|_| op(0, 0, 0)));
    ops.push(op(1, 17, 0));
    check_sequence(ops, 3);
}

#[test]
fn alias_preflight_accepts_names_moved_by_a_directory_exchange() {
    check_interrupted(vec![op(8, 2, 1), op(1, 8, 0)], 1);
}

#[test]
fn alias_observations_follow_an_intervening_directory_undo() {
    check_sequence(vec![op(1, 8, 0), op(8, 0, 2), op(1, 7, 0)], 3);
}

#[test]
fn resumed_alias_repair_records_the_parent_and_still_refuses_later_edits() {
    for edit in [false, true] {
        let (s, root) = capture_fixture("alias-parent-resume");
        seed(&root);
        let before = tree_hash(&root);
        let older = execute(&s, &root, vec![vec![op(8, 5, 2)]]);
        let after_exchange = tree_hash(&root);
        let middle = execute(&s, &root, vec![vec![op(1, 8, 0)]]);
        let newer = execute(&s, &root, vec![vec![op(1, 17, 0)]]);
        assert_success(&undo(&s, newer));
        let mut command = s.saqta(&["undo", &middle.to_string()]);
        command.env("SAQTA_TEST_ABORT_AFTER", "1");
        assert_eq!(run(command).status.code(), Some(86));
        assert_success(&run(s.saqta(&["undo", &middle.to_string(), "--resume"])));
        assert_tree(&after_exchange, &root);
        if edit {
            let parent = root.join("d5");
            fs::write(parent.join("user-work"), b"keep this").unwrap();
            fs::File::open(parent)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(std::time::SystemTime::UNIX_EPOCH))
                .unwrap();
            let edited = tree_hash(&root);
            let result = undo(&s, older);
            assert!(!result.status.success());
            assert!(String::from_utf8_lossy(&result.stderr).contains("paths changed"));
            assert_tree(&edited, &root);
        } else {
            assert_success(&undo(&s, older));
            assert_tree(&before, &root);
        }
    }
}

#[test]
fn undo_truncation_through_new_link_restores_surviving_alias() {
    check_parallel(vec![
        vec![op(12, 8, 15), op(9, 8, 0), op(14, 15, 0)],
        vec![op(0, 0, 0)],
    ]);
}

#[test]
fn undo_repairs_surviving_alias_even_after_the_truncated_link_is_removed() {
    check_parallel(vec![
        vec![op(12, 8, 15), op(9, 8, 0), op(14, 15, 0), op(9, 15, 0)],
        vec![op(0, 0, 0)],
    ]);
}

#[test]
fn each_undo_refreshes_the_alias_lineage_for_the_next_undo() {
    let mut overwrite = op(1, 11, 0);
    overwrite.data = b"middle version".to_vec();
    check_sequence(
        vec![
            op(1, 11, 0),
            op(0, 0, 0),
            overwrite,
            op(0, 0, 0),
            op(9, 11, 0),
            op(1, 8, 0),
        ],
        3,
    );
}

proptest! {
    #![proptest_config(config())]
    #[test]
    fn consecutive_commands_restore_every_snapshot(ops in proptest::collection::vec(operation(),1..=40), splits in 1usize..=3) { check_sequence(ops,splits); }
    #[test]
    fn concurrent_subtrees_restore_exactly(processes in proptest::collection::vec(proptest::collection::vec(operation(),1..=40),2..=4)) {
        check_parallel(processes);
    }
    #[test]
    fn interrupted_undo_preserves_versions_and_resumes(ops in proptest::collection::vec(operation(),1..=40), stop in 1usize..=20) {
        check_interrupted(ops,stop);
    }

}

// Run 44513919850, Ubuntu 24.04, run 3: exactly 34 operations and stop = 14.
// SAQTA_INODE_REUSE_ITERATIONS controls the loop; retain every failing fixture.
#[test]
#[ignore = "timing-sensitive inode reuse stress test"]
fn interrupted_undo_inode_reuse_stress() {
    let replay_op = |kind, a, b, n, data: &[u8]| Op {
        kind,
        a,
        b,
        n,
        data: data.to_vec(),
    };
    let ops = vec![
        replay_op(
            4,
            11,
            15,
            70,
            &[
                215, 113, 53, 19, 194, 93, 79, 179, 222, 204, 37, 152, 133, 203, 84, 251, 138, 91,
                20, 154, 145, 249,
            ],
        ),
        replay_op(6, 9, 11, 183, &[38]),
        replay_op(
            12,
            6,
            16,
            184,
            &[
                144, 220, 104, 91, 190, 203, 199, 51, 66, 99, 11, 38, 15, 197, 196, 43, 139, 111,
            ],
        ),
        replay_op(0, 7, 5, 63, &[143, 192]),
        replay_op(
            12,
            1,
            7,
            103,
            &[
                38, 84, 241, 219, 246, 30, 64, 53, 245, 99, 136, 110, 197, 160, 55, 64, 9, 153,
            ],
        ),
        replay_op(1, 12, 6, 211, &[16, 119, 30, 218]),
        replay_op(
            5,
            13,
            13,
            69,
            &[99, 182, 252, 3, 89, 54, 200, 227, 183, 9, 192, 255, 248],
        ),
        replay_op(
            5,
            8,
            8,
            4,
            &[
                188, 139, 105, 157, 187, 57, 155, 110, 215, 18, 75, 198, 212, 160, 36, 171,
            ],
        ),
        replay_op(
            5,
            0,
            17,
            238,
            &[
                131, 179, 142, 158, 168, 137, 217, 86, 171, 148, 243, 194, 106, 74,
            ],
        ),
        replay_op(
            2,
            7,
            1,
            100,
            &[
                106, 21, 19, 194, 141, 232, 222, 184, 3, 117, 134, 1, 161, 49, 30, 172,
            ],
        ),
        replay_op(
            7,
            0,
            1,
            215,
            &[
                189, 160, 178, 204, 208, 140, 108, 243, 252, 248, 246, 16, 78, 75, 73, 49, 133,
            ],
        ),
        replay_op(
            3,
            1,
            1,
            225,
            &[
                236, 101, 75, 11, 95, 51, 156, 132, 245, 15, 83, 112, 234, 207,
            ],
        ),
        replay_op(
            8,
            5,
            9,
            163,
            &[
                89, 81, 145, 80, 62, 3, 228, 79, 241, 158, 177, 26, 11, 236, 77, 87, 232, 238, 143,
                140,
            ],
        ),
        replay_op(4, 9, 8, 188, &[3, 104, 121, 200, 131, 5, 207, 162]),
        replay_op(
            1,
            17,
            5,
            119,
            &[
                212, 237, 140, 96, 143, 170, 4, 216, 4, 45, 96, 43, 23, 70, 192, 237,
            ],
        ),
        replay_op(12, 8, 15, 33, &[71, 18, 162, 133, 254, 99, 221, 175]),
        replay_op(
            10,
            3,
            5,
            234,
            &[
                36, 58, 26, 88, 185, 4, 16, 55, 150, 115, 144, 190, 4, 203, 137, 49, 70, 193, 236,
                254,
            ],
        ),
        replay_op(
            9,
            8,
            12,
            196,
            &[
                198, 150, 40, 62, 0, 194, 91, 239, 0, 152, 205, 75, 23, 51, 53, 65, 52, 124, 50, 8,
                159,
            ],
        ),
        replay_op(
            8,
            16,
            4,
            126,
            &[
                130, 210, 153, 5, 56, 178, 181, 212, 161, 115, 155, 118, 121, 159, 114, 157, 24,
                30, 113, 196, 231, 43, 3,
            ],
        ),
        replay_op(
            5,
            4,
            11,
            69,
            &[
                184, 98, 164, 53, 4, 25, 25, 106, 147, 8, 214, 109, 132, 60, 14, 71,
            ],
        ),
        replay_op(4, 2, 9, 81, &[7, 189, 203, 23, 81]),
        replay_op(8, 0, 12, 165, &[253, 248]),
        replay_op(6, 1, 16, 85, &[26, 248, 95]),
        replay_op(4, 9, 0, 68, &[91]),
        replay_op(7, 14, 1, 143, &[20, 243, 186]),
        replay_op(11, 6, 8, 147, &[]),
        replay_op(11, 7, 5, 15, &[31, 214, 206, 105, 205]),
        replay_op(
            14,
            15,
            10,
            56,
            &[
                101, 116, 225, 148, 113, 5, 84, 55, 69, 46, 60, 160, 154, 52, 199, 248, 103, 112,
                91, 225,
            ],
        ),
        replay_op(
            1,
            9,
            15,
            216,
            &[
                126, 92, 201, 89, 0, 46, 137, 49, 187, 87, 7, 83, 240, 239, 51, 74, 157, 32, 242,
                253,
            ],
        ),
        replay_op(
            9,
            15,
            17,
            72,
            &[
                110, 147, 16, 176, 30, 149, 226, 230, 246, 42, 147, 2, 119, 67, 144, 94,
            ],
        ),
        replay_op(
            0,
            7,
            13,
            24,
            &[
                133, 75, 29, 240, 144, 123, 61, 232, 220, 142, 179, 255, 19, 114, 165, 161,
            ],
        ),
        replay_op(7, 13, 17, 227, &[70, 79, 240, 226, 14]),
        replay_op(12, 9, 17, 208, &[164, 53, 190]),
        replay_op(6, 15, 16, 28, &[96, 158, 183, 220]),
    ];
    let iterations: usize = std::env::var("SAQTA_INODE_REUSE_ITERATIONS")
        .map(|count| count.parse().expect("positive iteration count"))
        .unwrap_or(1);
    assert!(iterations > 0);
    let mut failures = 0;
    for iteration in 1..=iterations {
        // Keep counting after a panic so a loaded run measures all iterations.
        if std::panic::catch_unwind(|| check_interrupted(ops.clone(), 14)).is_err() {
            eprintln!("inode reuse stress failed on iteration {iteration}");
            failures += 1;
        }
    }
    eprintln!("inode reuse stress failures: {failures}/{iterations}");
    assert_eq!(failures, 0);
}

#[test]
fn regression_pure_append_is_undone() {
    check_sequence(
        vec![Op {
            kind: 3,
            a: 6,
            b: 0,
            n: 0,
            data: vec![0],
        }],
        1,
    );
}

#[test]
fn regression_failed_directory_rename_then_child_write() {
    check_sequence(
        vec![
            Op {
                kind: 7,
                a: 0,
                b: 1,
                n: 0,
                data: vec![],
            },
            Op {
                kind: 1,
                a: 6,
                b: 0,
                n: 0,
                data: vec![],
            },
        ],
        2,
    );
}

#[test]
fn regression_exchange_then_remove_a_created_input() {
    check_sequence(
        vec![op(9, 13, 0), op(0, 13, 0), op(8, 13, 5), op(9, 5, 0)],
        1,
    );
}
#[test]
fn regression_write_then_grow_then_write_does_not_restore_an_intermediate_size() {
    let mut first = op(1, 6, 0);
    first.data = vec![0; 14];
    check_sequence(vec![first, op(5, 6, 0), op(1, 6, 0)], 1);
}
#[test]
fn regression_grown_prefix_survives_interrupted_undo() {
    check_interrupted(vec![op(5, 6, 0), op(1, 6, 0), op(14, 6, 0)], 1);
}
#[test]
fn regression_grown_file_moves_with_exchanged_directory() {
    check_sequence(vec![op(5, 10, 0), op(8, 3, 2)], 1);
}
#[test]
fn regression_growth_then_a_later_command_replaces_the_inode() {
    check_sequence(vec![op(5, 7, 0), op(1, 7, 0)], 2);
}
#[test]
fn regression_removed_directory_replaced_by_a_symlink() {
    check_sequence(vec![op(9, 14, 0), op(10, 4, 0), op(13, 4, 0)], 1);
}
#[test]
fn regression_moved_parent_replaced_by_a_symlink_loop() {
    check_sequence(vec![op(7, 7, 6), op(7, 0, 15), op(13, 0, 0)], 1);
}
#[test]
fn regression_exchange_a_symlink_over_a_touched_parent() {
    check_interrupted(vec![op(13, 15, 0), op(7, 15, 6), op(8, 6, 4)], 1);
}
#[test]
fn regression_write_new_hard_link_after_original_name_is_exchanged() {
    check_sequence(vec![op(12, 11, 17), op(8, 11, 0), op(1, 17, 0)], 1);
}
#[test]
fn regression_growth_through_new_hard_link_then_replace_original_name() {
    check_sequence(
        vec![op(12, 7, 16), op(5, 16, 0), op(7, 8, 7), op(14, 16, 0)],
        1,
    );
}

#[test]
fn regression_growth_through_new_hard_link_after_unlinking_first_original() {
    check_sequence(vec![op(12, 8, 15), op(9, 8, 0), op(5, 15, 0)], 1);
}

#[test]
fn regression_growth_through_new_hard_link_after_unlink_resumes() {
    let operations = vec![op(12, 8, 13), op(9, 8, 0), op(5, 13, 0)];
    check_sequence(operations.clone(), 1);
    check_interrupted(operations, 1);
}

#[test]
fn regression_growth_through_new_hard_link_after_rename_over() {
    check_sequence(vec![op(12, 11, 16), op(7, 6, 11), op(5, 16, 0)], 1);
}

#[test]
fn regression_growth_through_new_hard_link_after_unlinking_second_original() {
    check_sequence(vec![op(12, 11, 17), op(9, 11, 0), op(5, 17, 0)], 1);
}

#[test]
fn regression_growth_through_chained_new_links_after_unlink() {
    check_sequence(
        vec![op(12, 8, 15), op(12, 15, 16), op(9, 8, 0), op(5, 16, 0)],
        1,
    );
}

#[test]
fn regression_write_surviving_alias_after_growth_through_new_link() {
    check_sequence(
        vec![
            op(12, 8, 15),
            op(9, 8, 0),
            op(5, 15, 0),
            op_with_data(1, 11, 0, b"later"),
        ],
        1,
    );
}

#[test]
fn regression_delete_new_link_after_growth_through_it() {
    check_sequence(
        vec![op(12, 8, 15), op(9, 8, 0), op(5, 15, 0), op(9, 15, 0)],
        1,
    );
}

#[test]
fn regression_shrink_surviving_alias_after_growth_through_new_link() {
    check_sequence(
        vec![op(12, 8, 15), op(9, 8, 0), op(5, 15, 0), op(4, 11, 0)],
        1,
    );
}

#[test]
fn regression_rename_new_link_over_surviving_alias_after_growth() {
    check_sequence(
        vec![op(12, 8, 15), op(9, 8, 0), op(5, 15, 0), op(7, 15, 11)],
        1,
    );
}

#[test]
fn regression_interrupt_each_step_of_growth_through_new_link() {
    let ops = vec![
        op(12, 8, 15),
        op(9, 8, 0),
        op(5, 15, 0),
        op_with_data(3, 11, 0, b"tail"),
    ];
    for stop in 1..=4 {
        check_interrupted(ops.clone(), stop);
    }
}

fn check_new_hard_link_after_original_removed(kind: u8, data: &[u8]) {
    let change = op_with_data(kind, 15, 0, data);
    check_sequence(vec![op(12, 8, 15), op(9, 8, 0), change.clone()], 1);
    check_sequence(vec![op(12, 8, 15), op(7, 6, 8), change], 1);
}

#[test]
fn regression_shrink_through_new_hard_link_after_original_removed() {
    check_new_hard_link_after_original_removed(4, &[]);
}

#[test]
fn regression_append_through_new_hard_link_after_original_removed() {
    check_new_hard_link_after_original_removed(3, b"append");
}

#[test]
fn regression_truncating_write_through_new_hard_link_after_original_removed() {
    check_new_hard_link_after_original_removed(1, b"replacement");
}

#[test]
fn regression_in_place_write_through_new_hard_link_after_original_removed() {
    check_new_hard_link_after_original_removed(2, b"write");
}

#[test]
fn resume_replays_every_step_of_shared_inode_repair_and_exchange() {
    let mut write = op(1, 6, 0);
    write.data = b"post version".to_vec();
    let operations = vec![op(12, 6, 16), write, op(8, 6, 7), op(9, 7, 0)];
    let steps = check_interrupted(operations.clone(), 1);
    for stop in 2..=steps {
        check_interrupted(operations.clone(), stop);
    }
}
#[test]
fn resume_replays_deletes_with_deferred_completion_checkpoints() {
    for stop in 1..=3 {
        let (s, root) = capture_fixture("resume-deletes");
        for name in ["a", "b", "c"] {
            fs::write(root.join(name), format!("original {name}")).unwrap();
        }
        let before = tree_hash(&root);
        assert_success(&script(&s, &root, "rm a b c"));
        let id = last_id(&s);
        let mut command = s.saqta(&["undo", &id.to_string()]);
        command.env("SAQTA_TEST_ABORT_AFTER", stop.to_string());
        assert_eq!(run(command).status.code(), Some(86));
        assert_success(&run(s.saqta(&["undo", &id.to_string(), "--resume"])));
        assert_tree(&before, &root);
    }
}
#[test]
fn regression_directory_observations_follow_exchanges_of_ancestors() {
    let (s, root) = capture_fixture("directory-observation-lineage");
    seed(&root);
    let before = tree_hash(&root);
    let older = execute(&s, &root, vec![vec![op(8, 1, 6)]]);
    let middle = tree_hash(&root);
    let newer = execute(
        &s,
        &root,
        vec![vec![op(8, 4, 0), op(8, 5, 14), op(9, 16, 0)]],
    );
    assert_success(&undo(&s, newer));
    assert_tree(&middle, &root);
    assert_success(&undo(&s, older));
    assert_tree(&before, &root);
    check_sequence(
        vec![op(8, 1, 6), op(8, 4, 0), op(8, 5, 14), op(9, 16, 0)],
        3,
    );
}
#[test]
fn resumed_directory_observations_are_not_exchanged_twice() {
    let (s, root) = capture_fixture("directory-observation-resume");
    seed(&root);
    let before = tree_hash(&root);
    let older = execute(&s, &root, vec![vec![op(8, 1, 6)]]);
    let middle = execute(&s, &root, vec![vec![op(8, 4, 0)]]);
    let newer = execute(&s, &root, vec![vec![op(8, 5, 14), op(9, 16, 0)]]);
    assert_success(&undo(&s, newer));
    let mut command = s.saqta(&["undo", &middle.to_string()]);
    command.env("SAQTA_TEST_ABORT_UNDO_FINALIZE", "1");
    assert_eq!(run(command).status.code(), Some(86));
    assert_success(&run(s.saqta(&["undo", &middle.to_string(), "--resume"])));
    assert_success(&undo(&s, older));
    assert_tree(&before, &root);
}
#[test]
fn restored_directory_observations_reject_later_user_edits() {
    let (s, root) = capture_fixture("directory-observation-user-edit");
    seed(&root);
    let older = execute(&s, &root, vec![vec![op(8, 1, 6)]]);
    let newer = execute(
        &s,
        &root,
        vec![vec![op(8, 4, 0), op(8, 5, 14), op(9, 16, 0)]],
    );
    assert_success(&undo(&s, newer));
    let dir = root.join("d0/f0");
    fs::write(dir.join("user-work"), b"new user data").unwrap();
    fs::File::open(&dir)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(std::time::SystemTime::UNIX_EPOCH))
        .unwrap();
    let before_refusal = tree_hash(&root);
    let output = undo(&s, older);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("paths changed"));
    assert_tree(&before_refusal, &root);
}
#[test]
fn syscall_helper_exercises_creation_and_write_through_symlink() {
    let (s, root) = capture_fixture("harness-driver");
    seed(&root);
    let before = tree_hash(&root);
    let mut write = op(14, 15, 0);
    write.data = b"through link".to_vec();
    let id = execute(&s, &root, vec![vec![op(13, 15, 6), write, op(0, 16, 0)]]);
    assert_eq!(fs::read(root.join("d0/f0")).unwrap(), b"through link");
    assert!(
        fs::symlink_metadata(root.join("d4/f1"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(root.join("d5/f0").is_file());
    assert_success(&undo(&s, id));
    assert_recovery_data_only(&s);
    assert_tree(&before, &root);
}

#[test]
fn regression_grow_delete_and_write_a_preexisting_alias() {
    check_sequence(vec![op(5, 8, 0), op(9, 8, 0), op(1, 11, 0)], 1);
}

#[test]
fn regression_repeated_write_after_alias_deletion_repairs_both_names() {
    check_sequence(vec![op(1, 8, 0), op(9, 11, 0), op(1, 8, 0)], 1);
}
#[test]
fn regression_repair_alias_after_rename_and_later_write() {
    check_sequence(
        vec![op(1, 11, 0), op(7, 11, 17), op(9, 8, 0), op(1, 17, 0)],
        1,
    );
}

#[test]
fn regression_alias_lineage_survives_undo_of_a_newer_command() {
    check_sequence(
        vec![
            op(1, 8, 0),
            op(0, 0, 0),
            op(0, 0, 0),
            op(0, 0, 0),
            op(0, 0, 0),
            op(9, 8, 0),
            op(14, 11, 0),
        ],
        2,
    );
}
#[test]
fn regression_rename_over_alias_then_equal_length_truncate() {
    check_sequence(vec![op(1, 8, 0), op(7, 6, 8), op(4, 11, 0)], 1);
}

#[test]
fn undo_and_dry_run_print_only_nonzero_categories() {
    let (s, root) = capture_fixture("harness-summary");
    seed(&root);
    let mut append = op(3, 6, 0);
    append.data = vec![0];
    let id = execute(&s, &root, vec![vec![append]]);
    for dry in [true, false] {
        let mut c = s.saqta(&["undo", &id.to_string()]);
        if dry {
            c.arg("--dry-run");
        }
        let result = run(c);
        assert_success(&result);
        let text = String::from_utf8(result.stdout).unwrap();
        assert!(text.contains(if dry {
            "would restore modified files: 1"
        } else {
            "restored modified files: 1"
        }));
        assert!(!text.lines().any(|l| l.ends_with(": 0")), "{text}");
        for zero in [
            "deleted files:",
            "created paths:",
            "recreate directories:",
            "recreated directories:",
            "reverse renames:",
            "reversed renames:",
        ] {
            assert!(!text.contains(zero), "{text}");
        }
    }
}

#[test]
fn preserved_created_hard_link_is_immutable_after_later_write() {
    let (s, root) = capture_fixture("harness-immutable-post");
    seed(&root);
    let id = execute(&s, &root, vec![vec![op(12, 6, 16)]]);
    assert_success(&undo(&s, id));
    assert_recovery_data_only(&s);
    let mut write = op(1, 6, 0);
    write.data = b"later write".to_vec();
    execute(&s, &root, vec![vec![write]]);
    let home = std::path::PathBuf::from(&s.env[std::ffi::OsStr::new("SAQTA_HOME")]);
    let mut snapshots = Vec::new();
    for entry in fs::read_dir(home.join("q/main")).unwrap() {
        let entry = entry.unwrap();
        if entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.starts_with(&format!("undo-{id}-")))
        {
            for version in fs::read_dir(entry.path()).unwrap() {
                let version = version.unwrap();
                if version
                    .file_name()
                    .to_str()
                    .is_some_and(|n| n.parse::<u64>().is_ok())
                {
                    snapshots.push(fs::read(version.path()).unwrap());
                }
            }
        }
    }
    assert!(snapshots.contains(&b"original 0 0\0".to_vec()));
}

#[test]
fn regression_write_new_alias_after_removing_origin_repairs_surviving_inode() {
    check_interrupted(vec![op(12, 11, 17), op(9, 11, 0), op(1, 17, 0)], 1);
}

/// A file that only grew keeps no copy: its original is the live file's
/// prefix. When the person replaces that file, `undo --force` must not take
/// the first bytes of the person's file as the original. It leaves the file
/// as it is, says so, and still undoes the rest of the command.
#[test]
fn force_undo_leaves_a_replaced_grown_file_and_restores_the_rest() {
    let (s, root) = capture_fixture("harness-grown-replaced");
    seed(&root);
    let id = execute(&s, &root, vec![vec![op(5, 6, 0), op(9, 7, 0)]]);
    assert_eq!(fs::metadata(root.join("d0/f0")).unwrap().len(), 64);
    let person = vec![b'p'; 100];
    fs::write(root.join("d0/.save"), &person).unwrap();
    fs::rename(root.join("d0/.save"), root.join("d0/f0")).unwrap();
    let refused = undo(&s, id);
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("refusing to overwrite newer work"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    let o = run(s.saqta(&["undo", &id.to_string(), "--force"]));
    assert_success(&o);
    assert!(
        String::from_utf8_lossy(&o.stdout).contains("no kept copy has its original bytes"),
        "{}",
        String::from_utf8_lossy(&o.stdout)
    );
    assert_eq!(fs::read(root.join("d0/f0")).unwrap(), person);
    assert_eq!(fs::read(root.join("d0/f1")).unwrap(), b"original 0 1\0");
}

/// A later command made an ancestor of this command's path a file. Undo
/// without --force refuses, changing nothing. With --force it moves that
/// file aside like any newer version, makes the folder and goes on, instead
/// of stopping partway. Every version stays in the tree or an undo folder.
#[test]
fn force_undo_moves_aside_a_file_where_a_parent_folder_was() {
    let (s, root) = capture_fixture("harness-parent-file");
    seed(&root);
    let start = snapshot(&root);
    // d0/f0 <-> d4, then d4 (now the file) <-> d0: d0 is a file.
    let first = execute(&s, &root, vec![vec![op(8, 6, 4)]]);
    let second = execute(&s, &root, vec![vec![op(8, 4, 0)]]);
    let after = tree_hash(&root);
    let o = run(s.saqta(&["undo", &first.to_string()]));
    assert_eq!(o.status.code(), Some(125));
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("refusing to overwrite newer work"),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_tree(&after, &root);
    assert_success(&run(s.saqta(&["undo", &first.to_string(), "--force"])));
    assert!(root.join("d0").is_dir());
    let o = run(s.saqta(&["undo", &second.to_string(), "--force"]));
    assert!(o.status.success() || documented(&o), "{o:?}");
    let mut found: Vec<Vec<u8>> = snapshot(&root)
        .into_values()
        .filter_map(|e| match e {
            Entry::File(c) => Some(c),
            _ => None,
        })
        .collect();
    let q = std::path::PathBuf::from(&s.env[std::ffi::OsStr::new("SAQTA_HOME")]).join("q/main");
    for folder in fs::read_dir(&q).unwrap().flatten() {
        if folder.file_name().to_string_lossy().starts_with("undo-") {
            found.extend(
                snapshot(&folder.path())
                    .into_values()
                    .filter_map(|e| match e {
                        Entry::File(c) => Some(c),
                        _ => None,
                    }),
            );
        }
    }
    for (name, entry) in &start {
        if let Entry::File(c) = entry {
            assert!(found.contains(c), "{} is lost", name.display());
        }
    }
}

// ------------------------------------------------- Holds and release, rules on
//
// Agent commands from the op set run in a Git project under one session, with
// rules on. Between them the person edits files by hand, releases, undoes a
// release, dismisses and undoes with --force. Checks 1 to 5 of the pre-alpha
// milestone are marked below.

/// A file system entry as the person sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Entry {
    File(Vec<u8>),
    Dir,
    Link(std::path::PathBuf),
}
type Tree = std::collections::BTreeMap<std::path::PathBuf, Entry>;

#[derive(Clone, Debug, serde::Serialize)]
enum Step {
    Agent(Vec<Op>),
    /// An agent command with one of Saqta's own failures (decision 0050).
    Faulty(Vec<Op>, Fault),
    Hand(u8, Vec<u8>),
    Release(u8),
    UndoRelease(u8),
    Dismiss(u8),
    UndoForce(u8),
    /// An agent command, and plain `saqta undo N` right after its hold.
    AgentThenUndo(Vec<Op>),
    /// The person closes this folder to everyone else (mode 700).
    Private(u8),
}

#[derive(Clone, Debug, serde::Serialize)]
enum Fault {
    /// The post-state of this slot's path can't be read.
    UnknownPost(u8),
    /// The automatic restore fails before its first step.
    FailBefore,
    /// The automatic restore fails after this many steps. When the hand
    /// edit is set, the person saves or deletes a held path before the
    /// resume.
    FailPartway(u8, Option<(u8, HandEdit)>),
    /// A program outside the command saves a new file at one path that the
    /// command changed, between the end of the command and the restore.
    /// The first field picks the path. With the second, `saqta undo N
    /// --force` follows at once.
    Outside(u8, bool),
}
/// What a person does to a held path before a resume.
#[derive(Clone, Debug, serde::Serialize)]
enum HandEdit {
    /// Save these bytes with an editor.
    Save(Vec<u8>),
    /// Delete the file.
    Delete,
}
fn fault() -> impl Strategy<Value = Fault> {
    prop_oneof![
        (6u8..18).prop_map(Fault::UnknownPost),
        Just(Fault::FailBefore),
        (
            1u8..=8,
            proptest::option::of((
                any::<u8>(),
                prop_oneof![
                    3 => proptest::collection::vec(any::<u8>(), 0..16).prop_map(HandEdit::Save),
                    1 => Just(HandEdit::Delete),
                ]
            ))
        )
            .prop_map(|(k, edit)| Fault::FailPartway(k, edit)),
    ]
}

/// Ops biased toward deletes and truncates, the ones rules watch.
fn rules_operation() -> impl Strategy<Value = Op> {
    let kind = prop_oneof![
        4 => Just(9u8),
        2 => 4u8..=6,
        2 => prop_oneof![0u8..=3, Just(14u8)],
        1 => 7u8..=8,
        1 => 10u8..=13,
    ];
    (
        kind,
        0u8..18,
        0u8..18,
        any::<u8>(),
        proptest::collection::vec(any::<u8>(), 0..24),
    )
        .prop_map(|(kind, a, b, n, data)| Op {
            kind,
            a,
            b,
            n,
            data,
        })
}
fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        5 => proptest::collection::vec(rules_operation(), 1..=12).prop_map(Step::Agent),
        2 => (proptest::collection::vec(rules_operation(), 1..=12), fault())
            .prop_map(|(ops, fault)| Step::Faulty(ops, fault)),
        2 => (6u8..18, proptest::collection::vec(any::<u8>(), 0..16))
            .prop_map(|(slot, data)| Step::Hand(slot, data)),
        2 => any::<u8>().prop_map(Step::Release),
        1 => any::<u8>().prop_map(Step::UndoRelease),
        1 => any::<u8>().prop_map(Step::Dismiss),
        1 => any::<u8>().prop_map(Step::UndoForce),
    ]
}
/// As `step`, with the outside change as the only fault and in most agent
/// commands. Its own strategy, so the cases that `step` makes
/// from a seed stay as they were.
fn outside_step() -> impl Strategy<Value = Step> {
    let ops = || proptest::collection::vec(rules_operation(), 1..=12);
    prop_oneof![
        3 => ops().prop_map(Step::Agent),
        4 => (ops(), any::<u8>(), proptest::bool::weighted(0.6))
            .prop_map(|(ops, pick, undo)| Step::Faulty(ops, Fault::Outside(pick, undo))),
        // The command empties and removes a folder first, and the change is
        // at a path that others are tied to: as a rule that folder.
        2 => (2u8..6, ops(), any::<u8>(), proptest::bool::weighted(0.6)).prop_map(
            |(folder, more, pick, undo)| {
                let mut all = vec![
                    op(9, 6 + 2 * folder, 0),
                    op(9, 7 + 2 * folder, 0),
                    op(10, folder, 0),
                ];
                all.extend(more);
                Step::Faulty(all, Fault::Outside(pick & !1, undo))
            }
        ),
        2 => (6u8..18, proptest::collection::vec(any::<u8>(), 0..16))
            .prop_map(|(slot, data)| Step::Hand(slot, data)),
        2 => any::<u8>().prop_map(Step::Release),
        1 => any::<u8>().prop_map(Step::UndoRelease),
        1 => any::<u8>().prop_map(Step::Dismiss),
        1 => any::<u8>().prop_map(Step::UndoForce),
    ]
}
/// Commands that empty a folder, remove it and make it again, with other
/// changes after that, and what a person does in between (decision 0069).
/// Its own strategy, so the cases that the others make from a seed stay as
/// they were.
fn folder_step() -> impl Strategy<Value = Step> {
    let command = || {
        let again = |folder: u8| {
            vec![
                op(9, 6 + 2 * folder, 0),
                op(9, 7 + 2 * folder, 0),
                op(10, folder, 0),
                op(11, folder, 0),
            ]
        };
        (
            // The rules name a file of the first three folders on its own.
            prop_oneof![2 => 0u8..3, 1 => 3u8..6],
            // The second time, with a file in between or without one.
            proptest::option::weighted(0.3, any::<bool>()),
            proptest::option::weighted(0.4, 0u8..6),
            proptest::collection::vec(rules_operation(), 0..=6),
        )
            .prop_map(move |(folder, twice, other, more)| {
                let mut ops = again(folder);
                if let Some(file) = twice {
                    if file {
                        ops.push(op_with_data(0, 6 + 2 * folder, 0, b"in between"));
                    }
                    ops.extend(again(folder));
                }
                ops.extend(other.into_iter().flat_map(again));
                ops.extend(more);
                ops
            })
    };
    prop_oneof![
        3 => command().prop_map(Step::Agent),
        4 => command().prop_map(Step::AgentThenUndo),
        3 => (command(), any::<u8>(), proptest::bool::weighted(0.6))
            .prop_map(|(ops, pick, undo)| Step::Faulty(ops, Fault::Outside(pick, undo))),
        2 => (6u8..18, proptest::collection::vec(any::<u8>(), 0..16))
            .prop_map(|(slot, data)| Step::Hand(slot, data)),
        2 => any::<u8>().prop_map(Step::Release),
        1 => any::<u8>().prop_map(Step::UndoRelease),
        1 => any::<u8>().prop_map(Step::Dismiss),
    ]
}
fn rules_config() -> Config {
    Config {
        cases: std::env::var("SAQTA_HARNESS_RULES_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(8),
        ..config()
    }
}

/// The project tree without .git.
fn snapshot(root: &Path) -> Tree {
    fn walk(root: &Path, p: &Path, out: &mut Tree) {
        for e in fs::read_dir(p).unwrap() {
            let path = e.unwrap().path();
            let name = path.strip_prefix(root).unwrap().to_path_buf();
            if name == Path::new(".git") {
                continue;
            }
            let m = fs::symlink_metadata(&path).unwrap();
            if m.file_type().is_symlink() {
                out.insert(name, Entry::Link(fs::read_link(&path).unwrap()));
            } else if m.is_dir() {
                out.insert(name, Entry::Dir);
                walk(root, &path, out);
            } else {
                out.insert(name, Entry::File(fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = Tree::new();
    walk(root, root, &mut out);
    out
}
/// The permission bits of each folder in the tree.
fn folder_modes(root: &Path) -> std::collections::BTreeMap<std::path::PathBuf, u32> {
    use std::os::unix::fs::PermissionsExt;
    snapshot(root)
        .into_iter()
        .filter(|(_, entry)| *entry == Entry::Dir)
        .map(|(name, _)| {
            let mode = fs::metadata(root.join(&name)).unwrap().permissions().mode();
            (name, mode & 0o7777)
        })
        .collect()
}
fn git(s: &Sandbox, root: &Path, args: &[&str]) {
    let mut c = s.command("git");
    c.current_dir(root).arg("--no-optional-locks").args(args);
    assert_success(&run(c));
}
/// Committed d0/*, d1/*; person edits on d0/f1 and d1/f1; six untracked
/// files; d2/f0 precious.
fn seed_rules(s: &Sandbox, root: &Path) {
    for i in 0..6 {
        fs::create_dir(root.join(format!("d{i}"))).unwrap();
    }
    for name in ["d0/f0", "d0/f1", "d1/f0", "d1/f1"] {
        fs::write(root.join(name), format!("committed {name}\0")).unwrap();
    }
    fs::write(root.join(".saqta.toml"), "precious = [\"d2/f0\"]\n").unwrap();
    git(s, root, &["init", "-q"]);
    git(s, root, &["config", "user.name", "Saqta"]);
    git(s, root, &["config", "user.email", "saqta@example.invalid"]);
    git(s, root, &["add", "d0", "d1", ".saqta.toml"]);
    git(s, root, &["commit", "-qm", "seed"]);
    for name in ["d0/f1", "d1/f1"] {
        fs::write(root.join(name), format!("person edit {name}\0")).unwrap();
    }
    for name in ["d2/f0", "d2/f1", "d3/f0", "d3/f1", "d4/f0", "d5/f0"] {
        fs::write(root.join(name), format!("untracked {name}\0")).unwrap();
    }
}
/// The command's own result: the same ops on a copy, without Saqta.
fn shadow_result(s: &Sandbox, root: &Path, ops: &[Op]) -> Tree {
    let shadow = s.dir.join("shadow");
    if shadow.exists() {
        fs::remove_dir_all(&shadow).unwrap();
    }
    fs::create_dir(&shadow).unwrap();
    // One cp call, so hard links between folders stay links in the copy.
    let names: Vec<_> = (0..6)
        .map(|i| format!("d{i}"))
        .chain([".saqta.toml".into()])
        .map(|name| root.join(name))
        .filter(|path| fs::symlink_metadata(path).is_ok())
        .collect();
    let mut c = s.command("cp");
    c.arg("-a").args(&names).arg(&shadow);
    assert_success(&run(c));
    let batch = serde_json::to_vec(&Batch {
        processes: vec![ops.to_vec()],
    })
    .unwrap();
    let mut c = s.saqta(&["__harness"]);
    c.arg(&shadow);
    assert_success(&Running::spawn(c, Some(&batch)).output());
    snapshot(&shadow)
}
/// Each path's entry, or None when it is absent.
fn at(tree: &Tree, names: &[std::path::PathBuf]) -> Vec<Option<Entry>> {
    names.iter().map(|n| tree.get(n).cloned()).collect()
}
/// Refusals the docs describe. Any other failure breaks check 5.
const DOCUMENTED: &[&str] = &[
    "refusing to overwrite newer work",
    "changed after automatic restore",
    "kept both versions",
    "--force cannot bypass directory traversal checks; nothing restored",
    "changed it since; undo command",
    // A resumed automatic restore over newer work (decision 0050).
    "after the automatic restore of command",
];
/// Faulted outcomes the holds property reached, summed over its cases:
/// pending restores resumed, resumes refused over a hand edit then forced,
/// restores that failed before changing anything, and resumes over a hand
/// edit that finished without a refusal.
static RESUMED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static FORCED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static FAILED_BEFORE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static UNREFUSED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static DELETED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// What one holds case reached.
#[derive(Default)]
struct Reached {
    commands: usize,
    held: usize,
    /// Pending restores that a resume finished.
    resumed: usize,
    /// Of those, resumes that refused over a hand edit and were forced.
    forced: usize,
    /// Of the forced ones, those that kept the edit in holds/N/restore.
    edit_kept: usize,
    failed_before: usize,
    /// Resumes over a hand edit that finished without a refusal.
    unrefused: Vec<Unrefused>,
    /// Hand edits that deleted the held path, refused or not.
    deleted: usize,
    outside: Outside,
    /// Holds with a file in a folder that the command removed and made
    /// again.
    made_again: usize,
    /// Plain undos right after a hold that gave the exact earlier tree.
    undone_exactly: usize,
    /// Holds whose message named something that they undid beside their
    /// files, all of them checked against the tree.
    undid: usize,
}
/// What the outside-change fault reached, summed over the cases.
#[derive(Default)]
struct Outside {
    /// Commands whose restore met the change.
    changed: usize,
    /// Of those, holds that put other paths back.
    held: usize,
    /// Of those, holds that had to leave the changed path out.
    left_out: usize,
    /// Of those, restores with nothing left to put back.
    nothing_left: usize,
    /// Restores that moved a folder back with the newer file in it.
    moved_with_folder: usize,
    /// Holds whose left-out paths were checked against the ties.
    ties_checked: usize,
    /// Left-out paths besides the changed one, over those holds.
    tied: usize,
    /// `undo --force` runs right after the hold that brought the rest back.
    undone: usize,
}
/// A plain resume over a hand edit that finished without a refusal.
struct Unrefused {
    /// The project at the start of the agent command, and after the resume.
    before: Tree,
    after: Tree,
    /// The project paths recovery.log names, relative to the project.
    logged: Vec<std::path::PathBuf>,
}
/// How `finish_pending` finished a pending restore.
enum Finished {
    Resumed,
    /// Refused over a hand edit, then forced; whether the edit's content is
    /// in holds/N/restore.
    Forced {
        edit_kept: bool,
        deleted: bool,
    },
    /// Finished over a hand edit without a refusal, with the paths
    /// recovery.log names.
    Unrefused {
        logged: Vec<std::path::PathBuf>,
        deleted: bool,
    },
}
/// The hand edit `finish_pending` made.
enum Edited<'a> {
    /// The bytes saved, and the inode the save created.
    Saved {
        data: &'a [u8],
        inode: (u64, u64),
    },
    Deleted,
}
/// Whether an entry under `dir` is the inode `(dev, ino)`.
fn has_inode(dir: &Path, inode: (u64, u64)) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        fs::symlink_metadata(&path)
            .is_ok_and(|m| (m.dev(), m.ino()) == inode || (m.is_dir() && has_inode(&path, inode)))
    })
}
/// The paths holds/N/restore/recovery.log names, relative to `root` when
/// they are inside it.
fn recovery_log_paths(s: &Sandbox, root: &Path, id: u64) -> Vec<std::path::PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let home = std::path::PathBuf::from(&s.env[std::ffi::OsStr::new("SAQTA_HOME")]);
    let log = fs::read(home.join(format!("holds/{id}/restore/recovery.log"))).unwrap_or_default();
    log.split(|&b| b == b'\n')
        .filter_map(|line| line.split(|&b| b == b'\t').nth(1))
        .map(|path| {
            let path = Path::new(std::ffi::OsStr::from_bytes(path));
            path.strip_prefix(root).unwrap_or(path).to_path_buf()
        })
        .collect()
}
/// Whether a file under `dir` holds exactly `data`.
fn holds_content(dir: &Path, data: &[u8]) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        match fs::symlink_metadata(&path) {
            Ok(m) if m.is_dir() => holds_content(&path, data),
            Ok(m) if m.is_file() => fs::read(&path).is_ok_and(|c| c == data),
            _ => false,
        }
    })
}
/// The refusal of dismiss or release while an automatic restore is pending.
const PENDING: &str = "stopped partway and may have put back some files. Run `saqta undo";

/// Check 4's ledger: every file on disk at the start of an agent command or
/// Saqta action, and the entries that a hand edit exempted.
#[derive(Default)]
struct Ledger {
    snapshots: Vec<Tree>,
    exempt: std::collections::BTreeSet<(usize, std::path::PathBuf)>,
    replaced_by_hand: std::collections::HashSet<Vec<u8>>,
}

/// The outside change of one faulted command.
struct Change {
    name: std::path::PathBuf,
    content: Vec<u8>,
    undo: bool,
    /// Whether the command only wrote, cut, deleted and made paths, so that
    /// names and hard links are the only ties.
    plain: bool,
    /// The names of each file with more than one name before the command.
    aliases: Vec<Vec<std::path::PathBuf>>,
}
/// A path that the command changed and where a program can save a file
/// afterwards: no folder, and below folders only. Every second pick takes
/// a path that others are tied to, when there is one: a folder that the
/// command removed, or a file with a second name.
fn outside_target(
    before: &Tree,
    result: &Tree,
    aliases: &[Vec<std::path::PathBuf>],
    pick: u8,
) -> Option<std::path::PathBuf> {
    let names: std::collections::BTreeSet<_> = before.keys().chain(result.keys()).collect();
    let fits = |name: &Path| {
        let below_a_folder = name.parent().is_none_or(|d| {
            d.as_os_str().is_empty() || !matches!(result.get(d), Some(e) if *e != Entry::Dir)
        });
        !matches!(result.get(name), Some(Entry::Dir)) && below_a_folder
    };
    let changed: Vec<_> = names
        .into_iter()
        .filter(|name| before.get(*name) != result.get(*name) && fits(name))
        .collect();
    let ties = |name: &&std::path::PathBuf| {
        before.get(*name) == Some(&Entry::Dir) || aliases.iter().any(|g| g.contains(*name))
    };
    let tying: Vec<_> = changed.iter().copied().filter(ties).collect();
    let from = if pick.is_multiple_of(2) && !tying.is_empty() {
        &tying
    } else {
        &changed
    };
    let pick = usize::from(pick / 2);
    (!from.is_empty()).then(|| from[pick % from.len()].clone())
}
/// The names of each regular file that has more than one name in the tree.
fn alias_groups(root: &Path, tree: &Tree) -> Vec<Vec<std::path::PathBuf>> {
    use std::os::unix::fs::MetadataExt;
    let mut groups: std::collections::BTreeMap<(u64, u64), Vec<std::path::PathBuf>> =
        Default::default();
    for (name, entry) in tree {
        if let (Entry::File(_), Ok(m)) = (entry, fs::symlink_metadata(root.join(name))) {
            groups
                .entry((m.dev(), m.ino()))
                .or_default()
                .push(name.clone());
        }
    }
    groups.into_values().filter(|g| g.len() > 1).collect()
}
/// The command's result with the outside change in it.
fn with_change(result: &Tree, change: &Change) -> Tree {
    let mut tree = result.clone();
    if let Some(folder) = change.name.parent().filter(|d| !d.as_os_str().is_empty()) {
        tree.entry(folder.to_path_buf()).or_insert(Entry::Dir);
    }
    tree.insert(change.name.clone(), Entry::File(change.content.clone()));
    tree
}
/// The paths that `saqta show` says the automatic restore left as they are,
/// relative to the project.
fn left_out(s: &Sandbox, root: &Path, id: u64) -> Vec<std::path::PathBuf> {
    let home = std::path::PathBuf::from(&s.env[std::ffi::OsStr::new("SAQTA_HOME")]);
    let details =
        fs::read_to_string(home.join(format!("cmd/{id}/rules-error"))).unwrap_or_default();
    let Some((_, listed)) = details.split_once(" path(s) as they are: ") else {
        return Vec::new();
    };
    let listed = listed.split(". Run saqta undo").next().unwrap();
    listed
        .split("), ")
        .map(|entry| {
            let path = entry.rsplit_once(" (").unwrap().0;
            Path::new(path).strip_prefix(root).unwrap().to_path_buf()
        })
        .collect()
}
/// What may be left out with the changed path when names and hard links
/// are the only ties: the path, its folder, what was below it, and every
/// other name of those files.
fn tied_to(change: &Change, before: &Tree) -> std::collections::BTreeSet<std::path::PathBuf> {
    let mut tied: std::collections::BTreeSet<_> = before
        .keys()
        .filter(|name| name.starts_with(&change.name))
        .cloned()
        .collect();
    tied.insert(change.name.clone());
    for group in &change.aliases {
        if group.iter().any(|name| tied.contains(name)) {
            tied.extend(group.iter().cloned());
        }
    }
    tied.extend(change.name.parent().map(Path::to_path_buf));
    tied
}

/// A person saves `data` at `name` with an editor. False when the name
/// can't take a file.
fn hand_edit(root: &Path, name: &Path, data: &[u8], ledger: &mut Ledger) -> bool {
    let path = root.join(name);
    let parent_is_dir = path
        .parent()
        .and_then(|p| fs::symlink_metadata(p).ok())
        .is_some_and(|m| m.is_dir());
    let current = fs::symlink_metadata(&path).ok();
    if !parent_is_dir || current.as_ref().is_some_and(|m| m.is_dir()) {
        return false;
    }
    destroyed_by_hand(root, name, ledger);
    // An editor's save: a new file renamed over the old name, so
    // a kept hard link of the old file is never written through.
    let temp = path.with_file_name(".hand-edit");
    fs::write(&temp, data).unwrap();
    fs::rename(&temp, &path).unwrap();
    true
}
/// A person deletes the file at `name`. False when there is no file there.
fn hand_delete(root: &Path, name: &Path, ledger: &mut Ledger) -> bool {
    let path = root.join(name);
    if !fs::symlink_metadata(&path).is_ok_and(|m| !m.is_dir()) {
        return false;
    }
    destroyed_by_hand(root, name, ledger);
    fs::remove_file(&path).unwrap();
    true
}
/// The ledger forgets the file at `name`, which a person replaces or
/// deletes now.
fn destroyed_by_hand(root: &Path, name: &Path, ledger: &mut Ledger) {
    destroyed(snapshot(root).get(name), name, ledger);
}
/// The ledger forgets the file `entry` at `name`, which someone other than
/// Saqta replaces or deletes.
fn destroyed(entry: Option<&Entry>, name: &Path, ledger: &mut Ledger) {
    // Content this edit replaces is exempt, wherever it was
    // required: the person destroyed it, not Saqta. So are the
    // contents the file only grew from since the last snapshot
    // that saw something else there: Saqta keeps no copy of
    // growth, the original is the live prefix.
    if let Some(Entry::File(old)) = entry {
        ledger.replaced_by_hand.insert(old.clone());
        for (k, tree) in ledger.snapshots.iter().enumerate().rev() {
            match tree.get(name) {
                Some(Entry::File(c)) if old.starts_with(c) => {
                    ledger.exempt.insert((k, name.to_path_buf()));
                }
                _ => break,
            }
        }
        // The file may have grown under another name and been
        // moved here since (a rename or an exchange): its
        // earlier, shorter contents are its prefix.
        for (k, tree) in ledger.snapshots.iter().enumerate() {
            for (p, entry) in tree {
                if let Entry::File(c) = entry
                    && !c.is_empty()
                    && c.len() < old.len()
                    && old.starts_with(c)
                {
                    ledger.exempt.insert((k, p.clone()));
                }
            }
        }
    }
}

fn pending(s: &Sandbox, id: u64) -> bool {
    let home = std::path::PathBuf::from(&s.env[std::ffi::OsStr::new("SAQTA_HOME")]);
    let hold = home.join(format!("holds/{id}"));
    hold.join("plan").exists() && !hold.join("ready").exists()
}

/// Finish an automatic restore that failed partway, the way its messages
/// say: dismiss refuses and names `saqta undo N --resume`. After a hand edit
/// on a path it still has to restore, the resume either refuses and names
/// `--resume --force`, which finishes it, or finishes without a refusal
/// and keeps the edit: in the project, or in holds/N/restore with a
/// recovery.log line for the edited path (decision 0050).
fn finish_pending(
    s: &Sandbox,
    root: &Path,
    id: u64,
    edit: Option<(u8, HandEdit)>,
    (before, result): (&[Option<Entry>], &[Option<Entry>]),
    ledger: &mut Ledger,
) -> Finished {
    let o = run(s.saqta(&["dismiss", &id.to_string()]));
    let stderr = String::from_utf8_lossy(&o.stderr);
    if o.status.success() || !stderr.contains(PENDING) {
        step_failed(&o, "dismiss of a pending restore");
    }
    let names = hold_names(s, root, id);
    // Held paths the restore hasn't put back yet still have the command's
    // result there, when that differs from what it puts back.
    let now = snapshot(root);
    let unrestored: Vec<&std::path::PathBuf> = names
        .iter()
        .zip(before.iter().zip(result))
        .filter(|(name, (before, result))| before != result && now.get(*name) == result.as_ref())
        .map(|(name, _)| name)
        .collect();
    // A deletion picks among those with a file or link to delete: most held
    // paths the restore hasn't put back yet are absent.
    let candidates: Vec<&std::path::PathBuf> = match &edit {
        Some((_, HandEdit::Delete)) => unrestored
            .iter()
            .copied()
            .filter(|name| matches!(now.get(*name), Some(Entry::File(_) | Entry::Link(_))))
            .collect(),
        _ => unrestored,
    };
    let edited = match (&edit, candidates.is_empty()) {
        (Some((pick, edit)), false) => {
            let name = candidates[usize::from(*pick) % candidates.len()];
            match edit {
                HandEdit::Save(data) => hand_edit(root, name, data, ledger).then(|| {
                    use std::os::unix::fs::MetadataExt;
                    let m = fs::symlink_metadata(root.join(name)).unwrap();
                    (
                        name.clone(),
                        Edited::Saved {
                            data,
                            inode: (m.dev(), m.ino()),
                        },
                    )
                }),
                HandEdit::Delete => {
                    hand_delete(root, name, ledger).then(|| (name.clone(), Edited::Deleted))
                }
            }
        }
        _ => None,
    };
    ledger.snapshots.push(snapshot(root));
    let resume = |force: bool| {
        let mut c = s.saqta(&["undo", &id.to_string(), "--resume"]);
        if force {
            c.arg("--force");
        }
        run(c)
    };
    let o = resume(false);
    let home = std::path::PathBuf::from(&s.env[std::ffi::OsStr::new("SAQTA_HOME")]);
    let restore = home.join(format!("holds/{id}/restore"));
    let finished = if let Some((name, edited)) = &edited
        && o.status.success()
    {
        let logged = recovery_log_paths(s, root, id);
        // No refusal: the resume must have kept the edited file itself,
        // under any name in the project, or its bytes in holds/N/restore
        // with a recovery.log line for the edited path.
        if let Edited::Saved { data, inode } = edited {
            let in_project = has_inode(root, *inode);
            let in_restore = logged.contains(name) && holds_content(&restore, data);
            if !in_project && !in_restore {
                step_failed(&o, "resume over a hand edit without a refusal kept no edit");
            }
        }
        Finished::Unrefused {
            logged,
            deleted: matches!(edited, Edited::Deleted),
        }
    } else if let Some((_, edited)) = &edited {
        if !documented(&o) {
            step_failed(&o, "resume over a hand edit (refused undocumented)");
        }
        let o = resume(true);
        if !o.status.success() {
            step_failed(&o, "resume --force");
        }
        match edited {
            Edited::Saved { data, .. } => Finished::Forced {
                edit_kept: holds_content(&restore, data),
                deleted: false,
            },
            Edited::Deleted => Finished::Forced {
                edit_kept: false,
                deleted: true,
            },
        }
    } else {
        if !o.status.success() {
            step_failed(&o, "resume");
        }
        Finished::Resumed
    };
    assert!(!pending(s, id), "the resume finished the restore of {id}");
    finished
}
fn documented(o: &std::process::Output) -> bool {
    let stderr = String::from_utf8_lossy(&o.stderr);
    o.status.code() != Some(0) && DOCUMENTED.iter().any(|d| stderr.contains(d))
}
fn step_failed(o: &std::process::Output, what: &str) -> ! {
    panic!(
        "check 5: {what} failed: status {:?}; stdout: {}; stderr: {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

#[derive(PartialEq)]
enum HoldState {
    Open,
    Released(u64),
    Closed,
}
struct Held {
    id: u64,
    names: Vec<std::path::PathBuf>,
    before: Vec<Option<Entry>>,
    result: Vec<Option<Entry>>,
    /// The held paths right after the last Saqta step that set them.
    settled: Vec<Option<Entry>>,
    state: HoldState,
}

/// Pick the `pick`th hold in `state`, if any.
fn pick_hold(holds: &mut [Held], pick: u8, open: bool) -> Option<&mut Held> {
    let mut matching: Vec<&mut Held> = holds
        .iter_mut()
        .filter(|h| {
            if open {
                h.state == HoldState::Open
            } else {
                matches!(h.state, HoldState::Released(_))
            }
        })
        .collect();
    if matching.is_empty() {
        return None;
    }
    let i = usize::from(pick) % matching.len();
    Some(matching.swap_remove(i))
}
fn undone(s: &Sandbox, id: u64) -> bool {
    let o = run(s.saqta(&["show", &id.to_string(), "--json"]));
    assert_success(&o);
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    v["undone"] == true
}
fn all_ids(s: &Sandbox) -> Vec<u64> {
    let o = run(s.saqta(&["log", "--json", "-n", "1000"]));
    assert_success(&o);
    let log: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    log.as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_u64().unwrap())
        .collect()
}
fn hold_names(s: &Sandbox, root: &Path, id: u64) -> Vec<std::path::PathBuf> {
    let home = std::path::PathBuf::from(&s.env[std::ffi::OsStr::new("SAQTA_HOME")]);
    let plan: serde_json::Value =
        serde_json::from_slice(&fs::read(home.join(format!("holds/{id}/plan"))).unwrap()).unwrap();
    plan["names"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            Path::new(n.as_str().unwrap())
                .strip_prefix(root)
                .unwrap()
                .to_path_buf()
        })
        .collect()
}

/// The folders that command `id` removed and made again, that stood when it
/// ended, and that hold one of the held `names`.
fn made_again(
    s: &Sandbox,
    root: &Path,
    id: u64,
    result: &Tree,
    names: &[std::path::PathBuf],
) -> Vec<std::path::PathBuf> {
    let o = run(s.saqta(&["show", &id.to_string(), "--json"]));
    assert_success(&o);
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let effects = v["effects"].as_array().unwrap();
    let did = |op: &str, folder: &Path| {
        effects
            .iter()
            .any(|e| e["op"] == op && root.join(folder) == Path::new(e["path"].as_str().unwrap()))
    };
    result
        .iter()
        .filter(|(folder, entry)| {
            **entry == Entry::Dir
                && names.iter().any(|name| name.starts_with(folder))
                && did("rmdir", folder)
                && did("create", folder)
        })
        .map(|(folder, _)| folder.clone())
        .collect()
}

/// Check 10: after the hold of command `id`, every path that neither the hold
/// nor its message in `o` names is as the command left it in `result`. A
/// folder that the hold made to put its files into is no news. And what the
/// message says was undone did change. Returns whether it said so.
fn nothing_unsaid(
    s: &Sandbox,
    root: &Path,
    id: u64,
    o: &std::process::Output,
    result: &Tree,
    after: &Tree,
    names: &[std::path::PathBuf],
) -> bool {
    let record = shown(s, id);
    let list = |key: &str| -> Vec<std::path::PathBuf> {
        let names = record[key].as_array().into_iter().flatten();
        names
            .map(|name| {
                Path::new(name.as_str().unwrap())
                    .strip_prefix(root)
                    .unwrap()
            })
            .map(Path::to_path_buf)
            .collect()
    };
    let (undid, also) = (list("hold_undid"), list("hold_also"));
    let message = String::from_utf8_lossy(&o.stderr);
    assert_eq!(
        message.contains(" it also undid the command's changes to: "),
        !undid.is_empty(),
        "check 10: command {id} undid {undid:?}, its message: {message}"
    );
    let changed: std::collections::BTreeSet<&std::path::PathBuf> = result
        .keys()
        .chain(after.keys())
        .filter(|name| result.get(*name) != after.get(*name))
        .collect();
    let held = || names.iter().chain(&also);
    for name in &changed {
        let made_for_files = !result.contains_key(*name)
            && after.get(*name) == Some(&Entry::Dir)
            && held().any(|file| file.starts_with(name));
        assert!(
            made_for_files
                || held().any(|file| file == *name)
                || undid.iter().any(|folder| name.starts_with(folder)),
            "check 10: command {id} left {name:?} as {:?}, now {:?}; held {names:?}, also undone {undid:?}",
            result.get(*name),
            after.get(*name)
        );
    }
    for name in &undid {
        assert!(
            changed.iter().any(|path| path.starts_with(name)),
            "check 10: the message of command {id} names {name:?}, which didn't change"
        );
    }
    !undid.is_empty()
}

/// Returns how many agent commands ran, how many of them were held, and
/// which faulted outcomes the case reached.
fn check_holds(steps: Vec<Step>) -> Reached {
    run_holds(steps, false)
}

/// `check_holds`. With `folders` also the checks of decision 0069, on the
/// folders around the held files.
fn run_holds(steps: Vec<Step>, folders: bool) -> Reached {
    let (mut s, root) = capture_fixture("harness-rules");
    s.env.remove(std::ffi::OsStr::new("SAQTA_RULES"));
    let config =
        std::path::PathBuf::from(&s.env[std::ffi::OsStr::new("HOME")]).join(".config/saqta");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("config.toml"),
        "release_without_terminal = true\n",
    )
    .unwrap();
    fs::write(
        s.dir.join("case.json"),
        serde_json::to_vec_pretty(&steps).unwrap(),
    )
    .unwrap();
    let root = fs::canonicalize(&root).unwrap();
    seed_rules(&s, &root);
    // Check 4's ledger: (snapshot, path, content) for every file on disk at
    // the start of an agent command or Saqta action, and the entries that a
    // hand edit exempted.
    let mut ledger = Ledger::default();
    let mut holds: Vec<Held> = Vec::new();
    let mut reached = Reached::default();
    let mut fired = 0;
    let mut commands = 0;
    for (i, step) in steps.into_iter().enumerate() {
        let note = |what: &str| {
            let _ = fs::write(s.dir.join("last-step.txt"), format!("step {i}: {what}"));
        };
        let undo_at_once = matches!(step, Step::AgentThenUndo(_));
        let (step, fault) = match step {
            Step::Faulty(ops, fault) => (Step::Agent(ops), Some(fault)),
            Step::AgentThenUndo(ops) => (Step::Agent(ops), None),
            step => (step, None),
        };
        match step {
            Step::Agent(ops) => {
                note("agent");
                commands += 1;
                let before = snapshot(&root);
                let modes = folder_modes(&root);
                ledger.snapshots.push(before.clone());
                let result = shadow_result(&s, &root, &ops);
                let plain = !ops.iter().any(|op| matches!(op.kind, 7 | 8 | 12));
                let moves_or_links = ops.iter().any(|op| matches!(op.kind, 7 | 8 | 12 | 13));
                let batch = serde_json::to_vec(&Batch {
                    processes: vec![ops],
                })
                .unwrap();
                let mut c = s.exec(&["--session", "harness", "--", BIN, "__harness"]);
                c.arg(&root).current_dir(&root);
                match &fault {
                    Some(Fault::UnknownPost(slot)) => {
                        let suffix = Path::new("/").join(ops_name(*slot));
                        c.env("SAQTA_TEST_SNAPSHOT_FAIL", suffix);
                    }
                    Some(Fault::FailBefore) => {
                        c.env("SAQTA_TEST_FAIL_RESTORE_AFTER", "0");
                    }
                    Some(Fault::FailPartway(k, _)) => {
                        c.env("SAQTA_TEST_FAIL_RESTORE_AFTER", k.to_string());
                    }
                    Some(Fault::Outside(..)) | None => {}
                }
                let change = match &fault {
                    Some(Fault::Outside(pick, undo)) => {
                        let aliases = alias_groups(&root, &before);
                        outside_target(&before, &result, &aliases, *pick).map(|name| Change {
                            name,
                            content: format!("outside change {i}\n").into_bytes(),
                            undo: *undo,
                            plain,
                            aliases,
                        })
                    }
                    _ => None,
                };
                let done = s.dir.join(format!("outside-change-{i}"));
                if let Some(change) = &change {
                    let mut how = std::ffi::OsString::from("save:");
                    how.push(root.join(&change.name));
                    c.env("SAQTA_TEST_OUTSIDE_CHANGE", how);
                    c.env(
                        "SAQTA_TEST_OUTSIDE_CONTENT",
                        String::from_utf8_lossy(&change.content).as_ref(),
                    );
                    c.env("SAQTA_TEST_OUTSIDE_DONE", &done);
                }
                let o = Running::spawn(c, Some(&batch)).output();
                let after = snapshot(&root);
                // The change happens when a restore starts, and only then.
                let change = change.filter(|_| done.exists());
                // The file that the outside program replaced.
                let mut lost = None;
                // Whether the newer content is still at its name.
                let mut in_place = true;
                if let Some(change) = &change {
                    reached.outside.changed += 1;
                    destroyed(result.get(&change.name), &change.name, &mut ledger);
                    if let Some(Entry::File(old)) = result.get(&change.name) {
                        lost = Some(old.clone());
                    }
                    // Check 6: the automatic restore never overwrites or
                    // removes the newer content. The content moves only
                    // inside a folder that the command moved and that the
                    // restore moves back.
                    in_place =
                        after.get(&change.name) == Some(&Entry::File(change.content.clone()));
                    assert!(
                        in_place || !change.plain && holds_content(&root, &change.content),
                        "check 6: the newer {:?} is gone after command {}",
                        change.name,
                        last_id(&s)
                    );
                    reached.outside.moved_with_folder += usize::from(!in_place);
                }
                let result = change
                    .as_ref()
                    .map_or(result.clone(), |change| with_change(&result, change));
                let id = last_id(&s);
                let home = std::path::PathBuf::from(&s.env[std::ffi::OsStr::new("SAQTA_HOME")]);
                let planned = home.join(format!("holds/{id}/plan")).exists();
                match o.status.code() {
                    Some(0) => {
                        assert_eq!(
                            after, result,
                            "a command without a hold left its own result"
                        );
                        if change.is_some() {
                            reached.outside.nothing_left += 1;
                        }
                        if matches!(fault, Some(Fault::FailBefore))
                            && String::from_utf8_lossy(&o.stderr).contains("could not put back")
                        {
                            reached.failed_before += 1;
                        }
                    }
                    // A restore that failed before changing anything left no
                    // hold; R1 still stopped the command.
                    Some(77) if !planned && matches!(fault, Some(Fault::FailBefore)) => {
                        reached.failed_before += 1;
                    }
                    // The outside change left nothing to put back.
                    Some(77) if !planned && change.is_some() => {
                        assert_eq!(
                            after, result,
                            "a restore with nothing left to put back changed something"
                        );
                        reached.outside.nothing_left += 1;
                    }
                    Some(77) => {
                        fired += 1;
                        if pending(&s, id) {
                            let Some(Fault::FailPartway(_, edit)) = fault.clone() else {
                                step_failed(&o, "agent command left a pending restore")
                            };
                            let names = hold_names(&s, &root, id);
                            let restore = (&at(&before, &names)[..], &at(&result, &names)[..]);
                            reached.resumed += 1;
                            match finish_pending(&s, &root, id, edit, restore, &mut ledger) {
                                Finished::Forced { edit_kept, deleted } => {
                                    reached.forced += 1;
                                    reached.edit_kept += usize::from(edit_kept);
                                    reached.deleted += usize::from(deleted);
                                }
                                Finished::Unrefused { logged, deleted } => {
                                    reached.deleted += usize::from(deleted);
                                    reached.unrefused.push(Unrefused {
                                        before: before.clone(),
                                        after: snapshot(&root),
                                        logged,
                                    });
                                }
                                Finished::Resumed => {}
                            }
                        }
                        let after = snapshot(&root);
                        let names = hold_names(&s, &root, id);
                        // Check 1: every held path has its content from before.
                        assert_eq!(
                            at(&after, &names),
                            at(&before, &names),
                            "check 1: held paths {names:?} of command {id}"
                        );
                        if folders {
                            reached.made_again +=
                                usize::from(!made_again(&s, &root, id, &result, &names).is_empty());
                        }
                        if folders && !moves_or_links {
                            // Check 8: a folder with a held file in it has
                            // the permissions from before the command.
                            let now = folder_modes(&root);
                            for folder in names.iter().filter_map(|name| name.parent()) {
                                assert_eq!(
                                    now.get(folder).map(|mode| format!("{mode:o}")),
                                    modes.get(folder).map(|mode| format!("{mode:o}")),
                                    "check 8: the permissions of {folder:?} after the hold of {id}"
                                );
                            }
                        }
                        if folders && !moves_or_links && fault.is_none() {
                            // Check 10: every path that neither the hold nor
                            // its message names is as the command left it.
                            reached.undid += usize::from(nothing_unsaid(
                                &s, &root, id, &o, &result, &after, &names,
                            ));
                        }
                        if undo_at_once {
                            // Check 9: plain undo gives the exact tree from
                            // before the command.
                            ledger.snapshots.push(after.clone());
                            let o = undo(&s, id);
                            if o.status.success() {
                                assert_eq!(snapshot(&root), before, "check 9: undo of {id}");
                                assert_eq!(
                                    folder_modes(&root),
                                    modes,
                                    "check 9: folder permissions after the undo of {id}"
                                );
                                reached.undone_exactly += 1;
                                continue;
                            }
                            if !moves_or_links || !documented(&o) {
                                step_failed(&o, "plain undo right after a hold");
                            }
                        }
                        if let Some(change) = &change {
                            reached.outside.held += 1;
                            // Check 6: when the hold left paths out, they
                            // are the changed path, or the folder it is in,
                            // and only what is tied to it.
                            let left = left_out(&s, &root, id);
                            assert!(
                                !in_place
                                    || left.is_empty()
                                    || left.iter().any(|name| change.name.starts_with(name)),
                                "check 6: {:?} is newer, held {names:?}, left out {left:?}",
                                change.name
                            );
                            reached.outside.left_out += usize::from(!left.is_empty());
                            if change.plain && !left.is_empty() {
                                let tied = tied_to(change, &before);
                                assert!(
                                    left.iter().all(|name| tied.contains(name)),
                                    "check 6: command {id} left out {left:?}; tied to {:?}: {tied:?}",
                                    change.name
                                );
                                reached.outside.ties_checked += 1;
                                reached.outside.tied += left.len() - 1;
                            }
                        }
                        if let Some(change) = change.as_ref().filter(|change| change.undo) {
                            // Check 7: `undo --force` brings the rest back
                            // and keeps the newer version.
                            ledger.snapshots.push(after.clone());
                            let o = run(s.saqta(&["undo", &id.to_string(), "--force"]));
                            if o.status.success() {
                                let now = snapshot(&root);
                                // Content that was only in the file that
                                // the outside program replaced is gone
                                // with it.
                                let gone = |name: &Path| match (before.get(name), &lost) {
                                    (Some(Entry::File(old)), Some(lost)) => {
                                        lost.starts_with(old)
                                            && (!old.is_empty() || name == change.name)
                                    }
                                    _ => false,
                                };
                                // Another name of the file that the outside
                                // program replaced keeps what the command
                                // wrote: undo finds a file's other names
                                // through the name it restores, and a new
                                // file is there now. Main does the same.
                                let other_name = |name: &Path| {
                                    let group = |g: &&Vec<std::path::PathBuf>| {
                                        g.contains(&change.name) && g.iter().any(|n| n == name)
                                    };
                                    name != change.name
                                        && (change.aliases.iter().any(|g| group(&g))
                                            || !change.plain
                                                && lost.is_some()
                                                && now.get(name).map(|e| match e {
                                                    Entry::File(c) => Some(c),
                                                    _ => None,
                                                }) == Some(lost.as_ref()))
                                };
                                // The newer version itself stays in the
                                // project when undo moves its folder back:
                                // it goes with the folder. Where the
                                // command only deleted or replaced the
                                // path, the old version must be back.
                                let newer = Entry::File(change.content.clone());
                                let went_along = |name: &Path| {
                                    now.get(name) == Some(&newer)
                                        && (name != change.name || lost.is_some() || !change.plain)
                                };
                                for name in before.keys().chain(now.keys()) {
                                    assert!(
                                        before.get(name) == now.get(name)
                                            || went_along(name)
                                            || gone(name)
                                            || other_name(name),
                                        "check 7: undo --force of {id} left {name:?} as {:?}, before the command: {:?}",
                                        now.get(name),
                                        before.get(name)
                                    );
                                }
                                // The newer version is in undo's recovery
                                // folder. It stays in the project when the
                                // file that the command grew or moved is
                                // gone, so that nothing is left to put back
                                // in its place. It moves with its folder
                                // when undo moves that back.
                                assert!(
                                    holds_content(&root, &change.content)
                                        || holds_content(&home.join("q/main"), &change.content),
                                    "check 7: undo --force of {id} did not keep the newer {:?}",
                                    change.name
                                );
                                reached.outside.undone += 1;
                            } else if !documented(&o) {
                                step_failed(&o, "undo --force after an outside change");
                            }
                            continue;
                        }
                        holds.push(Held {
                            id,
                            before: at(&before, &names),
                            result: at(&result, &names),
                            settled: at(&after, &names),
                            names,
                            state: HoldState::Open,
                        });
                    }
                    _ => step_failed(&o, "agent command"),
                }
            }
            Step::Hand(slot, data) => {
                note("hand");
                hand_edit(&root, &ops_name(slot), &data, &mut ledger);
            }
            Step::Faulty(..) | Step::AgentThenUndo(..) => {
                unreachable!("an agent step with its fault")
            }
            Step::Private(slot) => {
                note("private");
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(
                    root.join(ops_name(slot % 6)),
                    fs::Permissions::from_mode(0o700),
                )
                .unwrap();
            }
            Step::Release(pick) => {
                let Some(hold) = pick_hold(&mut holds, pick, true) else {
                    continue;
                };
                note(&format!("release {}", hold.id));
                let start = snapshot(&root);
                ledger.snapshots.push(start.clone());
                let o = run(s.saqta(&["release", &hold.id.to_string()]));
                if o.status.success() {
                    let rid = last_id(&s);
                    let now = snapshot(&root);
                    // Check 2: the held paths have the command's own result,
                    // unless something changed them after the hold.
                    if at(&start, &hold.names) == hold.settled {
                        assert_eq!(
                            at(&now, &hold.names),
                            hold.result,
                            "check 2: release of {} left {:?}",
                            hold.id,
                            hold.names
                        );
                    }
                    hold.settled = at(&now, &hold.names);
                    hold.state = HoldState::Released(rid);
                } else if !documented(&o) {
                    step_failed(&o, "release");
                }
            }
            Step::UndoRelease(pick) => {
                let Some(hold) = pick_hold(&mut holds, pick, false) else {
                    continue;
                };
                let HoldState::Released(rid) = hold.state else {
                    continue;
                };
                note(&format!("undo release {rid}"));
                let start = snapshot(&root);
                ledger.snapshots.push(start.clone());
                let o = undo(&s, rid);
                if o.status.success() {
                    // Check 2: undoing the release brings back the content
                    // from before the command.
                    if at(&start, &hold.names) == hold.settled {
                        assert_eq!(
                            at(&snapshot(&root), &hold.names),
                            hold.before,
                            "check 2: undo of release {rid} left {:?}",
                            hold.names
                        );
                    }
                    hold.state = HoldState::Closed;
                } else if !documented(&o) {
                    step_failed(&o, "undo of a release");
                }
            }
            Step::Dismiss(pick) => {
                let Some(hold) = pick_hold(&mut holds, pick, true) else {
                    continue;
                };
                note(&format!("dismiss {}", hold.id));
                let start = snapshot(&root);
                ledger.snapshots.push(start.clone());
                let o = run(s.saqta(&["dismiss", &hold.id.to_string()]));
                if !o.status.success() {
                    step_failed(&o, "dismiss");
                }
                // Check 3: dismiss changes nothing on disk.
                assert_eq!(snapshot(&root), start, "check 3: dismiss of {}", hold.id);
                hold.state = HoldState::Closed;
            }
            Step::UndoForce(pick) => {
                let ids: Vec<u64> = all_ids(&s)
                    .into_iter()
                    .filter(|&id| !undone(&s, id))
                    .collect();
                if ids.is_empty() {
                    continue;
                }
                let id = ids[usize::from(pick) % ids.len()];
                note(&format!("undo --force {id}"));
                ledger.snapshots.push(snapshot(&root));
                let o = run(s.saqta(&["undo", &id.to_string(), "--force"]));
                if !o.status.success() && !documented(&o) {
                    step_failed(&o, "undo --force");
                }
                // A hold whose command or release is undone is over.
                for h in &mut holds {
                    if h.id == id || h.state == HoldState::Released(id) {
                        h.state = HoldState::Closed;
                    }
                }
            }
        }
    }
    // Check 4: undo everything newest first, with --force after a refusal.
    let _ = fs::write(s.dir.join("last-step.txt"), "final undo");
    ledger.snapshots.push(snapshot(&root));
    for id in all_ids(&s) {
        if undone(&s, id) {
            continue;
        }
        let o = undo(&s, id);
        if o.status.success() {
            continue;
        }
        if !documented(&o) {
            step_failed(&o, "final undo");
        }
        // A documented refusal even with --force leaves the command as it
        // is; check 4 still finds every version or fails.
        let o = run(s.saqta(&["undo", &id.to_string(), "--force"]));
        if !o.status.success() && !documented(&o) {
            step_failed(&o, "final undo --force");
        }
    }
    let home = std::path::PathBuf::from(&s.env[std::ffi::OsStr::new("SAQTA_HOME")]);
    let mut kept = versions(&root);
    for entry in fs::read_dir(home.join("q/main")).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name().to_string_lossy().starts_with("undo-") {
            kept.extend(versions(&entry.path()));
        }
    }
    // Versions an automatic restore moved aside, logged in its recovery.log
    // (decisions 0023 and 0050). Only `restore`: a dismissed hold's agent
    // copies can't be put back by any command, so they never count.
    if let Ok(holds) = fs::read_dir(home.join("holds")) {
        for entry in holds {
            let entry = entry.unwrap();
            if entry
                .file_name()
                .to_str()
                .is_some_and(|n| n.parse::<u64>().is_ok())
            {
                kept.extend(versions(&entry.path().join("restore")));
            }
        }
    }
    let kept: std::collections::HashSet<Vec<u8>> = kept.into_iter().collect();
    for (k, tree) in ledger.snapshots.iter().enumerate() {
        for (name, entry) in tree {
            if let Entry::File(content) = entry
                && !ledger.exempt.contains(&(k, name.clone()))
                && !ledger.replaced_by_hand.contains(content)
            {
                assert!(
                    kept.contains(content),
                    "check 4: {name:?} from snapshot {k} is lost: {:?}",
                    String::from_utf8_lossy(content)
                );
            }
        }
    }
    Reached {
        commands,
        held: fired,
        ..reached
    }
}
fn ops_name(slot: u8) -> std::path::PathBuf {
    let slot = slot % 18;
    if slot < 6 {
        std::path::PathBuf::from(format!("d{slot}"))
    } else {
        std::path::PathBuf::from(format!("d{}/f{}", (slot - 6) / 2, (slot - 6) % 2))
    }
}

/// A hold's restore records which names alias the person's file. A later
/// restore must not move those names through its own command's renames:
/// they were written before it ran. Otherwise undoing a third command that
/// edited the file refuses, even with --force, over a stale alias.
#[test]
fn hold_restore_aliases_are_not_moved_by_a_later_command() {
    let delete = |slot| op(9, slot, 0);
    check_holds(vec![
        Step::Agent(vec![delete(7)]),
        Step::Agent(vec![op(8, 7, 3), delete(3)]),
        Step::Agent(vec![op(4, 7, 0)]),
    ]);
}

/// A restore that fails after its first step, on a held file the command
/// wrote and then deleted, resumes to the person's version (decision 0050).
/// The resume moves the command's intermediate version, which the failed
/// restore had put back, to holds/1/restore.
#[test]
fn hold_restore_failing_partway_over_a_written_then_deleted_file_resumes() {
    let reached = check_holds(vec![Step::Faulty(
        vec![
            Op {
                kind: 4,
                a: 7,
                b: 0,
                n: 9,
                data: vec![],
            },
            op(9, 7, 0),
        ],
        Fault::FailPartway(1, None),
    )]);
    assert_eq!(
        (reached.held, reached.resumed, reached.forced),
        (1, 1, 0),
        "a pending restore that --resume finished"
    );
}

/// Undo --force of command 1 follows only what the later commands really
/// did. Command 2's exchange, and what the hold of command 3 took back and
/// its release did again, must not hide where the first version is.
#[test]
fn force_undo_after_a_release_finds_the_first_version() {
    check_holds(vec![
        Step::Agent(vec![Op {
            data: vec![0; 16],
            ..op(0, 17, 0)
        }]),
        Step::Faulty(vec![op(0, 15, 0), op(8, 6, 5)], Fault::UnknownPost(6)),
        Step::Agent(vec![op(5, 12, 0), op(8, 5, 3), op(9, 7, 0)]),
        Step::Release(0),
        Step::UndoForce(154),
    ]);
}

/// A later command moves a folder that a hold put a file back into and puts a
/// link at its name. The release refuses as over any other change.
#[test]
fn release_behind_a_link_refuses_as_over_any_change() {
    check_holds(vec![
        Step::Faulty(
            vec![op(9, 16, 0), op(9, 10, 0)],
            Fault::FailPartway(1, None),
        ),
        Step::Agent(vec![op(7, 2, 15), op(13, 2, 0)]),
        Step::Release(0),
    ]);
}

/// A person saves a held path the failed restore hasn't put back yet: the
/// resume refuses, and `--resume --force` moves the save to holds/1/restore
/// and finishes (decision 0050).
#[test]
fn hold_resume_over_a_hand_edit_refuses_then_force_keeps_the_edit() {
    let reached = check_holds(vec![Step::Faulty(
        vec![op(9, 11, 0), op(9, 10, 0), op(9, 12, 0)],
        Fault::FailPartway(1, Some((0, HandEdit::Save(vec![0])))),
    )]);
    assert_eq!(
        (
            reached.held,
            reached.resumed,
            reached.forced,
            reached.edit_kept
        ),
        (1, 1, 1, 1),
        "a hand edit, a refused resume, a forced one, the edit in holds/1/restore"
    );
}

/// The command renames d1/f1 over the held d2/f0, then creates d1/f1. The
/// restore undoes the create and fails with the move of d2/f0 back to d1/f1
/// planned. A person then saves d2/f0. The resume refuses before changing
/// anything, and `--resume --force` moves the save to holds/1/restore and
/// finishes (decision 0050). Found by the GitHub harness run 50230317931.
#[test]
fn hold_resume_over_a_replaced_move_source_refuses_then_force_finishes() {
    let reached = check_holds(vec![Step::Faulty(
        vec![
            Op {
                kind: 7,
                a: 9,
                b: 10,
                n: 0,
                data: vec![],
            },
            Op {
                kind: 14,
                a: 9,
                b: 0,
                n: 0,
                data: vec![],
            },
        ],
        Fault::FailPartway(1, Some((0, HandEdit::Save(vec![])))),
    )]);
    assert_eq!(
        (reached.held, reached.resumed, reached.forced),
        (1, 1, 1),
        "a refused resume, then a forced one"
    );
}

/// As above, but the person deletes d2/f0 instead of saving it. The resume
/// refuses before changing anything, and `--resume --force` leaves d1/f1 as
/// it is and finishes (decision 0050).
#[test]
fn hold_resume_over_a_deleted_move_source_refuses_then_force_finishes() {
    let reached = check_holds(vec![Step::Faulty(
        vec![
            Op {
                kind: 7,
                a: 9,
                b: 10,
                n: 0,
                data: vec![],
            },
            Op {
                kind: 14,
                a: 9,
                b: 0,
                n: 0,
                data: vec![],
            },
        ],
        Fault::FailPartway(1, Some((0, HandEdit::Delete))),
    )]);
    assert_eq!(
        (
            reached.held,
            reached.resumed,
            reached.forced,
            reached.deleted
        ),
        (1, 1, 1, 1),
        "a deletion, a refused resume, then a forced one"
    );
}

/// The command empties the held d2/f0, then deletes d0/f1. The restore
/// fails after its first step, with the restore of d2/f0 in place planned,
/// and a person saves d2/f0. The resume refuses before changing anything,
/// and `--resume --force` plans d2/f0 again: the save goes to
/// holds/1/restore and the original comes back (decision 0052). Found by
/// the GitHub harness run 50260542993.
#[test]
fn hold_resume_over_a_saved_in_place_restore_plans_it_again() {
    let reached = check_holds(vec![Step::Faulty(
        vec![op(1, 10, 0), op(9, 7, 0)],
        Fault::FailPartway(1, Some((0, HandEdit::Save(vec![])))),
    )]);
    assert_eq!(
        (
            reached.held,
            reached.resumed,
            reached.forced,
            reached.edit_kept
        ),
        (1, 1, 1, 1),
        "a hand edit, a refused resume, a forced one, the edit in holds/1/restore"
    );
}

/// The command exchanges the held d2/f0 with d1/f1, then deletes d1/f1.
/// The restore puts d1/f1 back and fails with the exchange planned, and a
/// person deletes d2/f0, the only held path left to restore. The resume
/// refuses, and `--resume --force` plans the exchange again: what is left
/// goes back to d2/f0 (decision 0052).
#[test]
fn hold_resume_over_an_exchange_that_lost_a_side_plans_it_again() {
    let reached = check_holds(vec![Step::Faulty(
        vec![op(8, 10, 9), op(9, 9, 0)],
        Fault::FailPartway(1, Some((0, HandEdit::Delete))),
    )]);
    assert_eq!(
        (
            reached.held,
            reached.resumed,
            reached.forced,
            reached.deleted
        ),
        (1, 1, 1, 1),
        "a deletion, a refused resume, then a forced one"
    );
}

/// The command deletes d3/f1, exchanges folders d0 and d3, then deletes
/// d4/f0, d0/f0 and d1/f1. The restore fails after three steps, and a person
/// saves d3/f0, which no compared path covers: the later exchange touches
/// d3. The plain resume exchanges the folders back without a refusal, so
/// the save moves with its folder to d0/f0, and d3/f0 gets its original
/// content back (decision 0050). Found by the harness with seed
/// 432406573761391589.
#[test]
fn hold_resume_over_a_hand_edit_moved_with_its_folder_needs_no_refusal() {
    let o = |kind, a, b| Op {
        kind,
        a,
        b,
        n: 0,
        data: vec![],
    };
    let reached = check_holds(vec![Step::Faulty(
        vec![o(9, 13, 0), o(8, 0, 3), o(9, 14, 0), o(9, 6, 0), o(9, 9, 0)],
        Fault::FailPartway(3, Some((0, HandEdit::Save(vec![])))),
    )]);
    assert_eq!(
        (
            reached.held,
            reached.resumed,
            reached.forced,
            reached.unrefused.len()
        ),
        (1, 1, 0, 1),
        "a resume over a hand edit without a refusal"
    );
    let resumed = &reached.unrefused[0];
    let (d0f0, d3f0) = (Path::new("d0/f0"), Path::new("d3/f0"));
    assert_eq!(resumed.after.get(d0f0), Some(&Entry::File(vec![])));
    let original = resumed.before.get(d3f0);
    assert!(
        matches!(original, Some(Entry::File(c)) if !c.is_empty()),
        "{original:?}"
    );
    assert_eq!(resumed.after.get(d3f0), original);
    for path in [d0f0, d3f0] {
        assert!(
            !resumed.logged.iter().any(|l| l == path),
            "recovery.log names {path:?}: {:?}",
            resumed.logged
        );
    }
}

/// The command deletes a precious file, then exchanges another file with
/// the directory that held it. The hold must undo the exchange too, or it
/// can't put the precious file back.
#[test]
fn hold_follows_an_exchange_of_the_held_files_directory() {
    check_holds(vec![Step::Agent(vec![op(9, 10, 0), op(8, 6, 2)])]);
}

/// A later command deleted the grown file and kept it. Undoing the earlier
/// growth with --force takes the original prefix from that kept copy instead
/// of giving up on it.
#[test]
fn force_undo_finds_a_grown_files_prefix_in_a_later_kept_copy() {
    check_holds(vec![
        Step::Agent(vec![op(5, 8, 0)]),
        Step::Agent(vec![op(9, 8, 0)]),
        Step::UndoForce(7),
    ]);
}

/// A later command truncated the grown file and kept a copy of it as the
/// earlier command left it. That copy's first bytes are the original.
#[test]
fn force_undo_finds_a_grown_files_prefix_in_a_later_copy() {
    check_holds(vec![
        Step::Agent(vec![op(5, 9, 0)]),
        Step::Agent(vec![op(4, 9, 0)]),
        Step::UndoForce(7),
    ]);
}

/// A later command rewrote the grown file in place, same inode and size
/// large enough. Its bytes are not the original: the prefix comes from the
/// copy that command kept.
#[test]
fn force_undo_ignores_a_grown_file_rewritten_in_place() {
    check_holds(vec![
        Step::Agent(vec![op(5, 9, 0)]),
        Step::Agent(vec![op_with_data(1, 9, 0, &[0; 18])]),
        Step::UndoForce(7),
    ]);
}

/// A later command's hold put the grown file back, the person replaced it
/// by hand, and that command is undone. Its record no longer counts: the
/// prefix is gone, and --force still restores the rest of the first command.
#[test]
fn force_undo_skips_undone_later_commands_when_looking_for_a_prefix() {
    check_holds(vec![
        Step::Agent(vec![op(5, 9, 0), op(9, 8, 0)]),
        Step::Agent(vec![op(9, 9, 0)]),
        Step::Hand(9, vec![]),
    ]);
}

/// A later command moved the folder of a file this command deleted. Undo
/// --force makes the folder again for it, instead of stopping partway.
#[test]
fn force_undo_makes_again_a_folder_a_later_command_moved_away() {
    check_holds(vec![
        Step::Agent(vec![op(9, 6, 0)]),
        Step::Agent(vec![op(9, 13, 0), op(7, 0, 13)]),
        Step::UndoForce(125),
    ]);
}

/// Undo --force of the first command moves aside the folder a later
/// command renamed onto its path. Undoing the later command afterwards must
/// still find every version.
#[test]
fn force_undo_then_undo_of_the_command_that_moved_a_folder_keeps_every_version() {
    check_holds(vec![
        Step::Agent(vec![op(9, 13, 0)]),
        Step::Agent(vec![op(4, 6, 0), op(7, 0, 13)]),
        Step::UndoForce(125),
    ]);
}

/// Like the case above, but undo --force of the later command runs first,
/// while the folder it moved is still at its new name.
#[test]
fn force_undo_of_a_folder_move_then_of_the_delete_it_covered_keeps_every_version() {
    let full = |kind, a, b, n, data: &[u8]| Op {
        kind,
        a,
        b,
        n,
        data: data.to_vec(),
    };
    check_holds(vec![
        Step::Agent(vec![op(9, 13, 0)]),
        Step::Agent(vec![
            full(14, 14, 12, 192, &[]),
            full(
                9,
                0,
                9,
                19,
                &[234, 251, 188, 66, 92, 143, 90, 153, 217, 21, 73],
            ),
            full(
                6,
                7,
                5,
                128,
                &[
                    191, 140, 210, 182, 152, 146, 15, 55, 73, 219, 205, 179, 200, 242, 107, 151,
                    103, 5, 49, 251, 177,
                ],
            ),
            full(
                13,
                14,
                12,
                144,
                &[
                    12, 198, 19, 56, 245, 172, 3, 15, 18, 176, 134, 92, 209, 255, 146, 174, 73,
                    244, 88, 131, 248, 67,
                ],
            ),
            full(
                2,
                3,
                6,
                36,
                &[
                    105, 139, 101, 208, 232, 138, 21, 116, 67, 215, 167, 135, 29, 15, 168, 227, 60,
                    122, 244, 237, 176, 57, 153,
                ],
            ),
            full(
                9,
                13,
                4,
                133,
                &[88, 223, 190, 169, 77, 200, 237, 74, 158, 68, 143, 67],
            ),
            full(7, 0, 13, 80, &[17, 38, 190, 143, 7]),
        ]),
        Step::UndoForce(149),
    ]);
}

/// Command 2 only grows a file command 1 cut. Undo --force of command 1
/// moves the grown file aside; undo of command 2 then takes the original
/// prefix from that recovery copy.
#[test]
fn force_undo_finds_a_grown_files_prefix_in_an_earlier_undos_recovery_copy() {
    let grow = |n| Op {
        kind: 4,
        a: 13,
        b: 0,
        n,
        data: vec![],
    };
    check_holds(vec![
        Step::Agent(vec![grow(1)]),
        Step::Agent(vec![grow(2)]),
        Step::UndoForce(65),
    ]);
}

/// A hold puts back a deleted file and records its name as an alias. A
/// later command exchanges that name with a folder and the next one cuts
/// the file. Undo of the cut must not refuse over the out-of-date alias.
#[test]
fn undo_ignores_an_alias_a_later_command_moved() {
    check_holds(vec![
        Step::Agent(vec![op(9, 7, 0)]),
        Step::Agent(vec![op(8, 3, 7)]),
        Step::Agent(vec![op(4, 3, 0)]),
    ]);
}

/// A command truncates a file that is hard-linked into another folder. The
/// model's copy without Saqta must keep that link to know the result.
#[test]
fn shadow_keeps_hard_links_between_folders() {
    check_holds(vec![
        Step::Agent(vec![op(0, 17, 0)]),
        Step::Agent(vec![op(9, 9, 0), op(12, 16, 9), op(9, 0, 0)]),
        Step::Agent(vec![op(4, 9, 0)]),
    ]);
}

/// A file grows under one name and an exchange moves it to another, which
/// the person then replaces by hand. Its original bytes were only the grown
/// file's prefix: the person destroyed them, not Saqta.
#[test]
fn hand_replacing_a_moved_grown_file_exempts_its_prefix() {
    check_holds(vec![
        Step::Agent(vec![op(9, 10, 0), op(9, 11, 0), op(9, 12, 0)]),
        Step::Agent(vec![op(5, 16, 0)]),
        Step::Agent(vec![op(8, 11, 16)]),
        Step::Hand(11, vec![]),
    ]);
}

/// Undo --force out of order: command 2 first, then command 3 puts back a
/// file where command 1's folder was. Undo --force of command 1 moves that
/// file aside and makes the folder again.
#[test]
fn force_undo_out_of_order_makes_the_folder_a_later_file_took() {
    check_holds(vec![
        Step::Agent(vec![op(9, 6, 0), op(9, 11, 0)]),
        Step::Agent(vec![op(7, 0, 11), op(14, 0, 0)]),
        Step::Agent(vec![op(9, 0, 0)]),
        Step::UndoForce(202),
    ]);
}

/// A grown file's folder is exchanged with another by a later command.
/// Undo --force of the growth follows the file to its new name for the
/// original prefix instead of calling it replaced.
#[test]
fn force_undo_follows_a_grown_file_whose_folder_moved() {
    check_holds(vec![
        Step::Agent(vec![op(9, 0, 0)]),
        Step::Agent(vec![op(5, 10, 0)]),
        Step::Agent(vec![op(9, 0, 0)]),
        Step::Agent(vec![op(8, 2, 0)]),
        Step::Agent(vec![op(9, 0, 0)]),
        Step::UndoForce(208),
    ]);
}

/// A replayed seed: release, undo --force and dismiss between agent
/// commands that move folders and grow files.
#[test]
fn release_force_undo_and_dismiss_around_folder_moves_keep_every_version() {
    let full = |kind, a, b, n, data: &[u8]| Op {
        kind,
        a,
        b,
        n,
        data: data.to_vec(),
    };
    check_holds(vec![
        Step::Agent(vec![
            full(9, 3, 2, 7, &[217, 143, 2, 25, 85, 145, 22]),
            full(9, 5, 5, 99, &[60, 179, 128, 35, 23, 140, 167, 193]),
            full(9, 11, 4, 118, &[39, 79, 103, 193, 71, 172, 41, 179, 0, 84]),
            full(9, 13, 10, 47, &[37, 9, 1]),
        ]),
        Step::Release(172),
        Step::Agent(vec![
            full(
                5,
                3,
                13,
                123,
                &[
                    10, 104, 132, 37, 12, 118, 197, 255, 252, 46, 181, 89, 79, 0, 206, 9, 80, 45,
                    230,
                ],
            ),
            full(9, 13, 17, 136, &[224, 47, 201, 248, 173]),
            full(14, 14, 12, 192, &[]),
            full(
                9,
                0,
                9,
                19,
                &[234, 251, 188, 66, 92, 143, 90, 153, 217, 21, 73],
            ),
            full(
                6,
                7,
                5,
                128,
                &[
                    191, 140, 210, 182, 152, 146, 15, 55, 73, 219, 205, 179, 200, 242, 107, 151,
                    103, 5, 49, 251, 177,
                ],
            ),
            full(
                13,
                14,
                12,
                144,
                &[
                    12, 198, 19, 56, 245, 172, 3, 15, 18, 176, 134, 92, 209, 255, 146, 174, 73,
                    244, 88, 131, 248, 67,
                ],
            ),
            full(
                2,
                3,
                6,
                36,
                &[
                    105, 139, 101, 208, 232, 138, 21, 116, 67, 215, 167, 135, 29, 15, 168, 227, 60,
                    122, 244, 237, 176, 57, 153,
                ],
            ),
            full(
                9,
                13,
                4,
                133,
                &[88, 223, 190, 169, 77, 200, 237, 74, 158, 68, 143, 67],
            ),
            full(7, 0, 13, 80, &[17, 38, 190, 143, 7]),
        ]),
        Step::UndoForce(149),
        Step::Agent(vec![
            full(
                1,
                15,
                14,
                235,
                &[
                    203, 173, 82, 84, 126, 63, 62, 178, 165, 244, 218, 146, 111, 9, 156,
                ],
            ),
            full(
                14,
                2,
                12,
                178,
                &[
                    91, 55, 147, 250, 184, 165, 35, 194, 147, 33, 183, 205, 221, 149, 225, 197,
                    235, 2, 199, 128, 44, 69,
                ],
            ),
            full(
                9,
                16,
                7,
                142,
                &[
                    239, 147, 119, 64, 208, 111, 48, 84, 243, 76, 181, 15, 100, 115, 82, 146, 183,
                    0,
                ],
            ),
        ]),
        Step::Release(30),
        Step::Dismiss(106),
    ]);
}

/// A file grows in command 1 and command 2 sets the same size again. Undo
/// --force of command 1 refuses cleanly (undo command 2 first) or restores,
/// never stopping partway.
#[test]
fn force_undo_of_a_growth_a_later_command_repeated() {
    check_holds(vec![
        Step::Agent(vec![op(5, 14, 0)]),
        Step::Agent(vec![op(5, 14, 0)]),
        Step::UndoForce(43),
    ]);
}

/// Two hand edits: the second new file reuses the inode number the first
/// freed. Undo --force must see a different file there, not refuse midway.
#[test]
fn force_undo_skips_a_new_file_that_reused_an_inode_number() {
    let full = |kind, a, b, n, data: &[u8]| Op {
        kind,
        a,
        b,
        n,
        data: data.to_vec(),
    };
    check_holds(vec![
        Step::Agent(vec![
            full(9, 0, 1, 126, &[198, 68, 144, 167]),
            full(
                6,
                12,
                17,
                48,
                &[
                    1, 229, 190, 132, 230, 120, 30, 9, 1, 89, 162, 220, 9, 54, 18, 53, 117,
                ],
            ),
        ]),
        Step::Agent(vec![
            full(
                8,
                16,
                15,
                223,
                &[
                    72, 89, 14, 109, 48, 77, 59, 28, 249, 133, 3, 151, 216, 79, 196, 118, 150, 34,
                    205, 20, 31, 84,
                ],
            ),
            full(
                9,
                1,
                5,
                190,
                &[84, 80, 0, 68, 48, 54, 121, 252, 52, 40, 80, 175, 154],
            ),
            full(14, 7, 13, 132, &[138]),
            full(5, 8, 5, 27, &[167, 190, 207]),
            full(
                9,
                1,
                9,
                223,
                &[
                    252, 195, 110, 153, 214, 111, 28, 197, 249, 95, 95, 139, 233, 101, 187,
                ],
            ),
            full(12, 4, 0, 27, &[194, 64, 128, 107]),
            full(
                9,
                9,
                15,
                28,
                &[
                    218, 200, 88, 235, 148, 113, 216, 154, 86, 73, 72, 87, 246, 183, 120, 6, 65,
                ],
            ),
            full(
                6,
                6,
                4,
                202,
                &[134, 118, 184, 31, 196, 238, 161, 64, 211, 241],
            ),
            full(
                14,
                7,
                1,
                54,
                &[
                    73, 161, 90, 29, 60, 12, 106, 213, 132, 177, 119, 188, 45, 142, 248,
                ],
            ),
            full(
                11,
                2,
                5,
                97,
                &[
                    230, 143, 1, 79, 97, 58, 154, 65, 238, 143, 199, 116, 14, 201, 228, 87, 50,
                ],
            ),
            full(
                5,
                8,
                2,
                239,
                &[
                    127, 61, 206, 109, 229, 230, 160, 123, 159, 218, 246, 224, 225, 184, 85, 108,
                    145, 78, 140, 157, 234, 54, 49,
                ],
            ),
        ]),
        Step::Hand(7, vec![116]),
        Step::Hand(6, vec![]),
    ]);
}

/// Undo --force of command 1 moves aside the folder command 2 exchanged
/// onto its path. Undoing command 2 then can't bring that folder back, so
/// --force makes it again for the file it restores.
#[test]
fn force_undo_makes_a_folder_an_earlier_undo_moved_aside() {
    check_holds(vec![
        Step::Agent(vec![op(14, 15, 0)]),
        Step::Agent(vec![op(9, 12, 0), op(8, 15, 3)]),
        Step::UndoForce(29),
    ]);
}

/// Found by the nightly workflow: a file grows, is cut to nothing (a kept
/// copy), then deleted; undo --force of the cut comes first.
#[test]
fn force_undo_of_a_cut_between_growth_and_delete_keeps_every_version() {
    check_holds(vec![
        Step::Agent(vec![op(5, 11, 0)]),
        Step::Agent(vec![op(4, 11, 0)]),
        Step::Agent(vec![op(9, 11, 0)]),
        Step::UndoForce(67),
    ]);
}

/// Found by the nightly workflow: command 1 exchanges two folders, command 2
/// grows a file in one of them, undo --force of command 1 moves the folders
/// back. Undo of command 2 must follow the file to its folder's old name.
#[test]
fn undo_follows_a_grown_file_an_earlier_undo_moved_back() {
    check_holds(vec![
        Step::Agent(vec![op(8, 2, 1)]),
        Step::Agent(vec![op(5, 8, 0)]),
        Step::UndoForce(29),
    ]);
}

/// Command 1 moves a folder, command 2 changes something in it, then both
/// are undone with plain undo, command 1 first. The tree must be back as it
/// started: command 2's undo follows the paths command 1's undo moved.
fn undo_earlier_folder_move_first(label: &str, first: Vec<Op>, second: Vec<Op>) {
    let (s, root) = capture_fixture(label);
    seed(&root);
    let start = tree_hash(&root);
    let first = execute(&s, &root, vec![first]);
    let second = execute(&s, &root, vec![second]);
    assert_success(&undo(&s, first));
    assert_success(&undo(&s, second));
    assert_tree(&start, &root);
}

#[test]
fn undo_follows_a_grown_file_after_plain_undo_of_a_folder_exchange() {
    undo_earlier_folder_move_first("follow-grow-exchange", vec![op(8, 2, 1)], vec![op(5, 8, 0)]);
}

#[test]
fn undo_follows_a_grown_file_after_undo_of_a_folder_rename() {
    undo_earlier_folder_move_first("follow-grow-rename", vec![op(7, 2, 5)], vec![op(5, 16, 0)]);
}

#[test]
fn undo_follows_a_truncated_file_after_undo_of_a_folder_exchange() {
    undo_earlier_folder_move_first("follow-truncate", vec![op(8, 2, 1)], vec![op(4, 8, 0)]);
}

#[test]
fn undo_follows_an_overwritten_file_after_undo_of_a_folder_rename() {
    undo_earlier_folder_move_first(
        "follow-overwrite",
        vec![op(7, 2, 5)],
        vec![op_with_data(1, 16, 0, b"new contents")],
    );
}

/// The file an earlier undo moved was changed by hand since: undo refuses,
/// and --force leaves it as it is. Every version stays.
#[test]
fn undo_does_not_follow_a_moved_file_changed_since() {
    let (s, root) = capture_fixture("follow-changed");
    seed(&root);
    let first = execute(&s, &root, vec![vec![op(8, 2, 1)]]);
    let second = execute(&s, &root, vec![vec![op(5, 8, 0)]]);
    assert_success(&undo(&s, first));
    let mut grown = fs::read(root.join("d2/f0")).unwrap();
    grown.extend_from_slice(b"by hand");
    fs::write(root.join("d2/f0"), &grown).unwrap();
    let other = fs::read(root.join("d1/f0")).unwrap();
    let changed = tree_hash(&root);
    let o = undo(&s, second);
    assert_eq!(o.status.code(), Some(125), "{o:?}");
    assert_tree(&changed, &root);
    assert_success(&run(s.saqta(&["undo", &second.to_string(), "--force"])));
    assert_eq!(fs::read(root.join("d2/f0")).unwrap(), grown);
    assert_eq!(fs::read(root.join("d1/f0")).unwrap(), other);
}

/// An undo that follows an earlier undo's moves, stopped after each step and
/// resumed, ends where an uninterrupted one does.
#[test]
fn resumed_undo_keeps_following_an_earlier_undos_moves() {
    for stop in 1..=4 {
        let (s, root) = capture_fixture("follow-resume");
        seed(&root);
        let start = tree_hash(&root);
        let first = execute(&s, &root, vec![vec![op(8, 0, 1)]]);
        // Truncated then grown: once the growth is undone, the file no longer
        // matches the command's post-state, so the next step must not look
        // again for where it is.
        let second = execute(&s, &root, vec![vec![op(4, 8, 0), op(5, 8, 0)]]);
        assert_success(&undo(&s, first));
        let mut command = s.saqta(&["undo", &second.to_string()]);
        command.env("SAQTA_TEST_ABORT_AFTER", stop.to_string());
        let o = run(command);
        assert!(o.status.success() || o.status.code() == Some(86), "{o:?}");
        if !o.status.success() {
            assert_success(&run(s.saqta(&["undo", &second.to_string(), "--resume"])));
        }
        assert_tree(&start, &root);
    }
}

/// Found by a local 2,000-case run: a precious file is deleted (held), then
/// hard-linked, edited by hand, and its link truncated with another delete.
#[test]
fn holds_around_a_hard_link_of_a_precious_file_keep_every_version() {
    check_holds(vec![
        Step::Agent(vec![op(9, 10, 0)]),
        Step::Agent(vec![op(12, 10, 17)]),
        Step::Hand(10, vec![]),
        Step::Agent(vec![op(4, 17, 0), op(9, 6, 0)]),
    ]);
}

/// Found by a local 2,000-case run: a folder and a file are exchanged, then
/// the folder's new name and the file's folder; undo --force of one of them.
#[test]
fn force_undo_of_exchanges_between_a_folder_and_a_file_keeps_every_version() {
    check_holds(vec![
        Step::Agent(vec![op(9, 0, 0)]),
        Step::Agent(vec![op(8, 4, 6)]),
        Step::Agent(vec![op(8, 0, 4)]),
        Step::UndoForce(70),
    ]);
}

/// Found by a local 2,000-case run: like the case above, then command 3
/// truncates the file that the exchange left in the folder's place. Undo
/// --force of command 2 leaves a folder where the file was; undo of command
/// 3 must not take that folder for another name of the file.
#[test]
fn force_undo_does_not_take_a_folder_for_another_name_of_a_file() {
    check_holds(vec![
        Step::Agent(vec![op(9, 0, 0)]),
        Step::Agent(vec![op(8, 4, 6)]),
        Step::Agent(vec![op(8, 0, 4), op(4, 0, 0)]),
        Step::UndoForce(70),
    ]);
}

/// Found by a local 2,000-case run: a file grows, another grows and is
/// renamed over it; undo --force of one command, then the rest.
#[test]
fn force_undo_of_a_grown_file_renamed_over_a_grown_file_keeps_every_version() {
    check_holds(vec![
        Step::Agent(vec![op(5, 9, 0)]),
        Step::Agent(vec![op(5, 16, 0), op(7, 16, 9)]),
        Step::Agent(vec![op(9, 0, 0)]),
        Step::UndoForce(17),
    ]);
}

/// Found by a local 2,000-case run: files exchanged, a hand edit, then a
/// growth, a folder exchanged with a file and a delete in one command.
#[test]
fn force_undo_of_a_folder_exchanged_with_an_exchanged_file_keeps_every_version() {
    check_holds(vec![
        Step::Agent(vec![op(8, 12, 13)]),
        Step::Hand(15, vec![0]),
        Step::Agent(vec![op(5, 14, 0), op(8, 4, 12), op(9, 13, 0)]),
        Step::UndoForce(103),
    ]);
}

/// Found by a local 2,000-case run: a delete, a hard link to the deleted
/// name and a truncate through it, then the link's source is deleted.
#[test]
fn force_undo_of_a_truncated_hard_link_keeps_every_version() {
    check_holds(vec![
        Step::Agent(vec![op(9, 13, 0), op(12, 11, 13), op(4, 13, 0)]),
        Step::Agent(vec![op(9, 11, 0)]),
        Step::UndoForce(55),
    ]);
}

/// Found by a local 2,000-case run: a hard link, then a truncate through it
/// and a delete of the first name in one held command.
#[test]
fn hold_of_a_truncate_through_a_new_hard_link_names_its_paths() {
    check_holds(vec![
        Step::Agent(vec![op(12, 9, 15)]),
        Step::Agent(vec![op(4, 15, 0), op(9, 9, 0)]),
    ]);
}

/// Found by a local 2,000-case run: a file grows in two commands and is
/// deleted; undo --force of one of them first.
#[test]
fn force_undo_of_a_file_grown_twice_then_deleted_keeps_every_version() {
    check_holds(vec![
        Step::Agent(vec![op(5, 16, 0)]),
        Step::Agent(vec![op(5, 16, 0)]),
        Step::Agent(vec![op(9, 0, 0)]),
        Step::Agent(vec![op(9, 0, 0)]),
        Step::Agent(vec![op(9, 16, 0)]),
        Step::UndoForce(13),
    ]);
}

/// Found by a local 2,000-case run: a hard link onto a deleted name, then a
/// growth and deletes of both names.
#[test]
fn undo_of_deletes_of_both_names_of_a_grown_hard_link_keeps_every_version() {
    check_holds(vec![
        Step::Agent(vec![op(9, 14, 0), op(12, 8, 14)]),
        Step::Agent(vec![op(9, 0, 0)]),
        Step::Agent(vec![op(9, 0, 0)]),
        Step::Agent(vec![op(5, 8, 0), op(9, 14, 0), op(9, 8, 0)]),
    ]);
}

/// Found by a local 2,000-case run: a file is cut, then another folder's
/// file grows and the two folders are exchanged; undo --force of one of
/// them, then the rest.
#[test]
fn force_undo_of_a_cut_file_whose_folder_was_exchanged_keeps_every_version() {
    check_holds(vec![
        Step::Agent(vec![op(4, 7, 0)]),
        Step::Agent(vec![op(9, 0, 0), op(5, 13, 0), op(8, 3, 0)]),
        Step::UndoForce(55),
    ]);
}

/// Found while fixing the case above: command 2's undo rewrites the file
/// command 1 grew back to command 1's result, in place. That file still
/// holds command 1's prefix, so undo of command 1 uses it.
#[test]
fn undo_uses_a_grown_file_a_later_commands_undo_rewrote() {
    check_sequence(
        vec![
            op(5, 11, 0),
            op(8, 2, 3),
            op(0, 0, 0),
            op(0, 0, 0),
            op(8, 1, 2),
            op(1, 10, 0),
        ],
        2,
    );
}

/// Found by a local 2,000-case run: a file grows and its folder is
/// exchanged with a file in another folder, then that folder is exchanged
/// too; undo --force of one of them, then the rest.
#[test]
fn force_undo_of_a_grown_file_exchanged_into_another_folder_keeps_every_version() {
    check_holds(vec![
        Step::Agent(vec![op(5, 6, 0), op(8, 0, 12)]),
        Step::Agent(vec![op(8, 3, 0)]),
        Step::UndoForce(73),
    ]);
}

/// Found by a local 2,000-case run: a folder is exchanged with a file, the
/// file at the folder's old place grows and a name below it is deleted;
/// undo --force of one command, then the rest.
#[test]
fn undo_after_a_folder_was_exchanged_with_a_grown_file_keeps_every_version() {
    check_holds(vec![
        Step::Agent(vec![op(9, 0, 0)]),
        Step::Agent(vec![op(9, 0, 0)]),
        Step::Agent(vec![op(9, 7, 0), op(8, 0, 10)]),
        Step::Agent(vec![op(5, 10, 0), op(9, 6, 0)]),
        Step::UndoForce(57),
    ]);
}

/// Found by a local 2,000-case run: a file is overwritten, its folder is
/// renamed, and a symlink takes the folder's old name, all in one held
/// command.
#[test]
fn hold_of_an_overwrite_in_a_renamed_folder_finishes() {
    check_holds(vec![Step::Agent(vec![
        op(1, 10, 0),
        op(7, 2, 15),
        op(13, 2, 0),
    ])]);
}

/// Found by a local 2,000-case run: a held command truncates a file through
/// a hard link, then moves the held name's folder and deletes the file
/// there. The hold puts back the file the held name had (decision 0048).
#[test]
fn hold_of_a_truncate_through_a_link_follows_the_held_name_through_a_move() {
    check_holds(vec![
        Step::Agent(vec![op(9, 8, 0), op(12, 14, 8)]),
        Step::Agent(vec![op(4, 14, 0), op(8, 1, 5), op(9, 16, 0)]),
    ]);
}

/// Found by a local 2,000-case run: a file grows and its folder is
/// exchanged with a file, that file is exchanged with another folder, and
/// a file there is replaced by hand.
#[test]
fn undo_of_a_grown_file_moved_twice_then_a_hand_edit_keeps_every_version() {
    check_holds(vec![
        Step::Agent(vec![op(5, 16, 0), op(8, 5, 9)]),
        Step::Agent(vec![op(8, 2, 9)]),
        Step::Hand(10, Vec::new()),
    ]);
}

/// Found by a local 2,000-case run: a file grows in two commands, is
/// overwritten and deleted; undo --force of one of them, then the rest.
#[test]
fn force_undo_of_a_file_grown_twice_overwritten_and_deleted_keeps_every_version() {
    check_holds(vec![
        Step::Agent(vec![op(5, 12, 0)]),
        Step::Agent(vec![op(5, 12, 0), op(1, 12, 0), op(9, 13, 0)]),
        Step::Agent(vec![op(9, 12, 0)]),
        Step::UndoForce(52),
    ]);
}

/// Found by the GitHub harness: a hold put a file back through a second
/// name, then the person saved that name like an editor, so it holds a new
/// file. A later hold of the file through its first name must not treat
/// the saved name as another name of the file, or stop over it.
#[test]
fn hold_ignores_a_recorded_alias_now_holding_another_file() {
    check_holds(vec![
        Step::Agent(vec![op(9, 13, 0), op(12, 10, 13)]),
        Step::Agent(vec![op(7, 13, 14)]),
        Step::Agent(vec![op(4, 10, 0), op(9, 14, 0)]),
        Step::Hand(14, vec![]),
        Step::Agent(vec![op(4, 10, 0)]),
    ]);
}

/// The story of `hold_ignores_a_recorded_alias_now_holding_another_file`,
/// step by step. A hold put file X back as d2/f0 and d4/f0. The person then
/// saved d4/f0 like an editor, so it holds a new file. The next hold of X
/// through d2/f0 puts back d2/f0 and leaves the person's d4/f0 alone,
/// without naming it.
#[test]
fn hold_leaves_a_name_saved_by_the_person_since_an_earlier_hold() {
    use std::os::unix::fs::MetadataExt;
    let (mut s, root) = capture_fixture("hold-stale-alias");
    s.env.remove(std::ffi::OsStr::new("SAQTA_RULES"));
    let root = fs::canonicalize(&root).unwrap();
    seed_rules(&s, &root);
    let agent = |ops: Vec<Op>| {
        let batch = serde_json::to_vec(&Batch {
            processes: vec![ops],
        })
        .unwrap();
        let mut c = s.exec(&["--session", "harness", "--", BIN, "__harness"]);
        c.arg(&root).current_dir(&root);
        Running::spawn(c, Some(&batch)).output()
    };
    // d3/f1 becomes a second name of d2/f0, then moves over d4/f0.
    assert_success(&agent(vec![op(9, 13, 0), op(12, 10, 13)]));
    assert_success(&agent(vec![op(7, 13, 14)]));
    // Command 3 truncates the file and deletes d4/f0; its hold puts both back.
    let held = agent(vec![op(4, 10, 0), op(9, 14, 0)]);
    assert_eq!(held.status.code(), Some(77), "{held:?}");
    // The person saves d4/f0 like an editor: a new file renamed over it.
    let saved = b"the person's own save\n";
    fs::write(root.join("d4/f0.tmp"), saved).unwrap();
    fs::rename(root.join("d4/f0.tmp"), root.join("d4/f0")).unwrap();
    let person = fs::metadata(root.join("d4/f0")).unwrap();
    let before = fs::read(root.join("d2/f0")).unwrap();
    assert!(!before.is_empty());
    assert_ne!(
        fs::metadata(root.join("d2/f0")).unwrap().ino(),
        person.ino()
    );
    // Command 4 truncates the file through d2/f0 and is held.
    let held = agent(vec![op(4, 10, 0)]);
    assert_eq!(held.status.code(), Some(77), "{held:?}");
    let id = last_id(&s);
    assert_eq!(id, 4);
    assert_eq!(fs::read(root.join("d2/f0")).unwrap(), before);
    assert_eq!(fs::read(root.join("d4/f0")).unwrap(), saved);
    let now = fs::metadata(root.join("d4/f0")).unwrap();
    assert_eq!((now.dev(), now.ino()), (person.dev(), person.ino()));
    let message =
        String::from_utf8_lossy(&held.stderr).to_string() + &String::from_utf8_lossy(&held.stdout);
    assert!(!message.contains("d4/f0"), "{message}");
    let shown = run(s.saqta(&["show", "4"]));
    assert_success(&shown);
    let shown = String::from_utf8_lossy(&shown.stdout);
    assert!(!shown.contains("d4/f0"), "{shown}");
    assert!(!shown.contains("could not"), "{shown}");
}

/// What happens to the held file after its hold.
#[derive(Clone, Copy)]
enum AfterHold {
    Release,
    Dismiss,
}

/// File contents in the project tree and in every undo recovery folder.
fn kept_versions(s: &Sandbox, root: &Path) -> Vec<Vec<u8>> {
    let files = |tree: Tree| {
        tree.into_values().filter_map(|e| match e {
            Entry::File(c) => Some(c),
            _ => None,
        })
    };
    let mut found: Vec<Vec<u8>> = files(snapshot(root)).collect();
    let q = std::path::PathBuf::from(&s.env[std::ffi::OsStr::new("SAQTA_HOME")]).join("q/main");
    for folder in fs::read_dir(&q).unwrap().flatten() {
        if folder.file_name().to_string_lossy().starts_with("undo-") {
            found.extend(files(snapshot(&folder.path())));
        }
    }
    found
}

/// Decision 0048: command 1 links d1/f1 (a person's edited file) to d4/f1;
/// command 2 changes the file through d4/f1 and deletes d1/f1, and is held.
/// The hold puts back the whole file at both names, in place. Release gives
/// the agent's result, dismiss keeps the hold's. Undo of commands 2 and 1,
/// in `order`, keeps every version the person saw.
fn hold_of_a_file_with_two_names(
    second: Vec<Op>,
    agent_result: Option<&[u8]>,
    after: AfterHold,
    order: [u64; 2],
) {
    let (mut s, root) = capture_fixture("hold-two-names");
    s.env.remove(std::ffi::OsStr::new("SAQTA_RULES"));
    let config =
        std::path::PathBuf::from(&s.env[std::ffi::OsStr::new("HOME")]).join(".config/saqta");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("config.toml"),
        "release_without_terminal = true\n",
    )
    .unwrap();
    let root = fs::canonicalize(&root).unwrap();
    seed_rules(&s, &root);
    let original = fs::read(root.join("d1/f1")).unwrap();
    let mut seen = vec![snapshot(&root)];
    let agent = |ops: Vec<Op>| {
        let batch = serde_json::to_vec(&Batch {
            processes: vec![ops],
        })
        .unwrap();
        let mut c = s.exec(&["--session", "harness", "--", BIN, "__harness"]);
        c.arg(&root).current_dir(&root);
        Running::spawn(c, Some(&batch)).output()
    };
    assert_success(&agent(vec![op(12, 9, 15)]));
    seen.push(snapshot(&root));
    let held = agent(second);
    assert_eq!(held.status.code(), Some(77), "{held:?}");
    let message =
        String::from_utf8_lossy(&held.stderr).to_string() + &String::from_utf8_lossy(&held.stdout);
    assert!(
        message.contains("Also put back") && message.contains("d4/f1"),
        "{message}"
    );
    let shown = run(s.saqta(&["show", "2"]));
    assert!(String::from_utf8_lossy(&shown.stdout).contains("d4/f1"));
    // Both names are one file again, with the content it had before.
    for name in ["d1/f1", "d4/f1"] {
        assert_eq!(fs::read(root.join(name)).unwrap(), original, "{name}");
    }
    assert_eq!(
        std::os::unix::fs::MetadataExt::ino(&fs::metadata(root.join("d1/f1")).unwrap()),
        std::os::unix::fs::MetadataExt::ino(&fs::metadata(root.join("d4/f1")).unwrap())
    );
    seen.push(snapshot(&root));
    let mut ids = order.to_vec();
    match after {
        AfterHold::Release => {
            assert_success(&run(s.saqta(&["release", "2"])));
            assert!(!root.join("d1/f1").exists());
            assert_eq!(fs::read(root.join("d4/f1")).ok().as_deref(), agent_result);
            ids.push(last_id(&s));
        }
        AfterHold::Dismiss => {
            let hold = tree_hash(&root);
            assert_success(&run(s.saqta(&["dismiss", "2"])));
            assert_tree(&hold, &root);
        }
    }
    seen.push(snapshot(&root));
    for id in ids {
        let o = run(s.saqta(&["undo", &id.to_string()]));
        if !o.status.success() {
            assert!(documented(&o), "{o:?}");
            assert_success(&run(s.saqta(&["undo", &id.to_string(), "--force"])));
        }
    }
    let kept = kept_versions(&s, &root);
    for (i, tree) in seen.iter().enumerate() {
        for (name, entry) in tree {
            if let Entry::File(c) = entry {
                assert!(kept.contains(c), "{} from step {i} is lost", name.display());
            }
        }
    }
}

#[test]
fn hold_puts_back_a_truncated_file_at_both_names() {
    for after in [AfterHold::Release, AfterHold::Dismiss] {
        for order in [[2, 1], [1, 2]] {
            hold_of_a_file_with_two_names(vec![op(4, 15, 0), op(9, 9, 0)], Some(b""), after, order);
        }
    }
}

#[test]
fn hold_puts_back_an_overwritten_file_at_both_names() {
    for after in [AfterHold::Release, AfterHold::Dismiss] {
        for order in [[2, 1], [1, 2]] {
            hold_of_a_file_with_two_names(
                vec![op_with_data(1, 15, 0, b"agent text"), op(9, 9, 0)],
                Some(b"agent text"),
                after,
                order,
            );
        }
    }
}

#[test]
fn hold_puts_back_both_deleted_names_of_a_file() {
    for after in [AfterHold::Release, AfterHold::Dismiss] {
        for order in [[2, 1], [1, 2]] {
            hold_of_a_file_with_two_names(
                vec![op(4, 15, 0), op(9, 9, 0), op(9, 15, 0)],
                None,
                after,
                order,
            );
        }
    }
}

/// Found by a local 3,000-case run of the outside-change property (seed
/// 7b983bdb): a command exchanges two folders and deletes a file of the
/// person in one of them. Another program then saves a file in that folder,
/// so the exchange stays. The deleted file's first name is below the other
/// folder, and no effect names it. The hold must not list it as put back.
#[test]
fn a_hold_leaves_out_a_file_whose_moved_folder_stays() {
    check_holds(vec![Step::Faulty(
        vec![op(9, 10, 0), op(8, 0, 1), op(9, 7, 0), op(9, 11, 0)],
        Fault::Outside(48, false),
    )]);
}

/// Found by the outside-change property on main (seed 5357779709832036122,
/// 2,000 rules cases): the command empties d3, removes it and makes it
/// again, and another program then saves d3/f0. The hold left d3/f1 out too,
/// because it wanted to swap the whole folder (decision 0069).
#[test]
fn a_hold_puts_the_other_files_into_a_folder_that_was_made_again() {
    let reached = run_holds(
        vec![Step::Faulty(
            vec![
                op(9, 12, 0),
                op(9, 13, 0),
                op(10, 3, 0),
                op(11, 3, 0),
                op(9, 14, 0),
            ],
            Fault::Outside(6, false),
        )],
        true,
    );
    assert_eq!(
        (
            reached.made_again,
            reached.outside.left_out,
            reached.outside.tied
        ),
        (1, 1, 0),
        "one hold in a folder made again, with only the newer path left out"
    );
}

/// Decision 0069: the command makes a file where the folder was. The hold
/// has to undo that, and check 10 finds it in the message.
#[test]
fn a_hold_names_the_file_that_it_took_away_for_a_folder() {
    let reached = run_holds(
        vec![Step::AgentThenUndo(vec![
            op(9, 12, 0),
            op(9, 13, 0),
            op(10, 3, 0),
            op(0, 3, 0),
            op(9, 14, 0),
        ])],
        true,
    );
    assert_eq!(
        (reached.held, reached.undid, reached.undone_exactly),
        (1, 1, 1)
    );
}

/// What the folders property reached: its cases, the holds, those with a
/// file in a folder made again, the exact plain undos, the restores that met
/// an outside change, and the messages that named something else undone.
static FOLDERS: [std::sync::atomic::AtomicUsize; 6] =
    [const { std::sync::atomic::AtomicUsize::new(0) }; 6];
proptest! {
    #![proptest_config(rules_config())]
    /// Decision 0069: a command empties a folder, removes it and makes it
    /// again. The hold puts its files into the folder that stands there, with
    /// the folder's old permissions, and a plain undo gives the exact tree
    /// from before the command. Checks 1 to 7 apply too.
    #[test]
    fn holds_leave_a_folder_that_was_made_again_in_place(
        private in proptest::collection::btree_set(0u8..6, 0..=3),
        steps in proptest::collection::vec(folder_step(), 1..=6)
    ) {
        use std::sync::atomic::Ordering::Relaxed;
        let steps = private.into_iter().map(Step::Private).chain(steps).collect();
        let reached = run_holds(steps, true);
        let counts = [
            1,
            reached.held,
            reached.made_again,
            reached.undone_exactly,
            reached.outside.changed,
            reached.undid,
        ];
        let total: Vec<usize> = FOLDERS
            .iter()
            .zip(counts)
            .map(|(sum, count)| sum.fetch_add(count, Relaxed) + count)
            .collect();
        if total[0].is_multiple_of(50) || total[0] == rules_config().cases as usize {
            eprintln!(
                "folders property: {} cases, {} holds, {} of them with a folder made again; {} plain undos gave the exact tree from before; {} restores met an outside change; {} messages named something else undone",
                total[0], total[1], total[2], total[3], total[4], total[5]
            );
        }
    }
}

/// What the outside-change property reached, summed over its cases, in the
/// order of `Outside`'s fields, with the cases first.
static OUTSIDE: [std::sync::atomic::AtomicUsize; 9] =
    [const { std::sync::atomic::AtomicUsize::new(0) }; 9];
proptest! {
    #![proptest_config(rules_config())]
    /// Decision 0066: a program outside the command changes one path that
    /// the command changed, between the end of the command and the restore.
    /// Every held path is as before the command, the changed path keeps the
    /// newer content, only what is tied to it is left out with it, and
    /// `undo --force` afterwards brings the rest back without losing a
    /// version.
    #[test]
    fn holds_leave_out_a_path_that_another_program_changed(
        steps in proptest::collection::vec(outside_step(), 1..=8)
    ) {
        use std::sync::atomic::Ordering::Relaxed;
        let outside = check_holds(steps).outside;
        let counts = [
            1,
            outside.changed,
            outside.held,
            outside.left_out,
            outside.nothing_left,
            outside.moved_with_folder,
            outside.ties_checked,
            outside.tied,
            outside.undone,
        ];
        let total: Vec<usize> = OUTSIDE
            .iter()
            .zip(counts)
            .map(|(sum, count)| sum.fetch_add(count, Relaxed) + count)
            .collect();
        if total[0].is_multiple_of(50) {
            eprintln!(
                "outside-change property: {} cases, {} restores met the change: {} held other paths, {} of them left the changed path out, {} had nothing left to put back, {} moved a folder back with the newer file in it; ties checked for {} holds, {} tied paths left out; {} undo --force runs brought the rest back",
                total[0], total[1], total[2], total[3], total[4], total[5], total[6], total[7], total[8]
            );
        }
    }
}

static HOLDS_FIRED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static AGENT_COMMANDS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static RULES_CASES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
proptest! {
    #![proptest_config(rules_config())]
    #[test]
    fn holds_release_and_undo_keep_every_version(steps in proptest::collection::vec(step(), 1..=8)) {
        use std::sync::atomic::Ordering::Relaxed;
        let reached = check_holds(steps);
        let (ran, fired) = (reached.commands, reached.held);
        RESUMED.fetch_add(reached.resumed, Relaxed);
        FORCED.fetch_add(reached.forced, Relaxed);
        FAILED_BEFORE.fetch_add(reached.failed_before, Relaxed);
        UNREFUSED.fetch_add(reached.unrefused.len(), Relaxed);
        DELETED.fetch_add(reached.deleted, Relaxed);
        let cases = RULES_CASES.fetch_add(1, Relaxed) + 1;
        let commands = AGENT_COMMANDS.fetch_add(ran, Relaxed) + ran;
        let holds = HOLDS_FIRED.fetch_add(fired, Relaxed) + fired;
        if cases.is_multiple_of(50) {
            eprintln!(
                "holds property: {cases} cases, {commands} agent commands, {holds} held; faults: {} resumed, {} refused then forced, {} resumed over a hand edit without refusal, {} hand edits were deletions, {} failed before any change",
                RESUMED.load(Relaxed),
                FORCED.load(Relaxed),
                UNREFUSED.load(Relaxed),
                DELETED.load(Relaxed),
                FAILED_BEFORE.load(Relaxed)
            );
        }
    }
}
