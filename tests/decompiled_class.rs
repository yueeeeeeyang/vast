//! 正常测试直接使用已编译的样例。更新样例时，在 tests/fixtures/java_class 中执行：
//! `javac --release 8 -g -encoding UTF-8 Threshold.java NestedBlocks.java`，
//! `javac --release 17 -g -encoding UTF-8 Score.java`，
//! `javac --release 21 -g -encoding UTF-8 Kind.java`。
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/java_class")
        .join(name)
}

/// 子进程与真实 GUI 共用可执行文件；限制等待时间也能捕捉错误进入图形入口的回归。
fn run_worker(path: &Path) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_vast"))
        .arg("--vast-decompile-class")
        .arg(path)
        .env_remove("JAVA_HOME")
        .env("PATH", "")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("等待反编译进程超时：{}", path.display());
        }
        thread::sleep(Duration::from_millis(10));
    }
    child.wait_with_output().unwrap()
}

fn source(path: &Path) -> String {
    let output = run_worker(path);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let source = String::from_utf8(output.stdout).unwrap();
    assert!(
        source.lines().any(|line| line == "package fixture;"),
        "{source}"
    );
    assert!(!source.contains("$JCDC-BLOCK-ERROR"), "{source}");
    source
}

#[test]
fn worker_renders_record_and_java_21_switch_without_a_java_runtime() {
    let directory = tempfile::tempdir().unwrap();
    let renamed = directory.path().join("成绩 样本.CLASS");
    fs::copy(fixture("Score.class"), &renamed).unwrap();
    let record = source(&renamed);
    for fragment in ["record Score(int points)", "int clamp()", "return ", "?"] {
        assert!(record.contains(fragment), "{record}");
    }

    let switches = source(&fixture("Kind.class"));
    for fragment in [
        "switch",
        "case String",
        "case Integer",
        ".trim()",
        "\"other\"",
    ] {
        assert!(switches.contains(fragment), "{switches}");
    }
}

#[test]
fn worker_renders_available_inner_class_and_opens_a_lone_outer_class() {
    let directory = tempfile::tempdir().unwrap();
    let outer = directory.path().join("Threshold.class");
    let inner = directory.path().join("Threshold$Label.class");
    fs::copy(fixture("Threshold.class"), &outer).unwrap();
    let standalone = source(&outer);
    assert!(
        standalone.contains("atLeast(") && standalone.contains(" -> "),
        "{standalone}"
    );

    fs::copy(fixture("Threshold$Label.class"), &inner).unwrap();
    let combined = source(&outer);
    assert!(
        combined.contains("class Label") && combined.contains("\"合格\""),
        "{combined}"
    );
    let selected = source(&inner);
    assert!(
        selected.contains("String text()") && selected.contains("\"合格\""),
        "{selected}"
    );
}

#[test]
fn worker_indents_static_initializers_inside_the_class() {
    let java = source(&fixture("NestedBlocks.class"));
    assert!(
        java.contains("\n    static {\n        System.out.println(\"ready\");\n    }\n"),
        "{java}"
    );
}

#[test]
fn worker_preserves_anonymous_class_loop_and_branch_indentation() {
    let java = source(&fixture("NestedBlocks.class"));
    let nested = r#"        return new Runnable() {
            public void run() {
                int count = 3;
                while (count > 0) {
                    if (count != 1) {
                        System.out.println("{");
                    } else {
                        System.out.println("}");
                    }
                    --count;
                }
            }
        };"#;
    assert!(java.contains(nested), "{java}");
}

#[test]
fn worker_preserves_local_class_member_indentation() {
    let java = source(&fixture("NestedBlocks.class"));
    let local = r#"        class LocalTask implements Runnable {
            LocalTask() {
            }
            public void run() {
                System.out.println("local");
            }
        }"#;
    assert!(java.contains(local), "{java}");
}

#[test]
fn worker_preserves_field_indentation_for_anonymous_class_initializers() {
    let java = source(&fixture("NestedBlocks.class"));
    let initializer = r#"        public static final Runnable TASK = new Runnable() {
            public void run() {
                System.out.println("field");
            }
        };"#;
    assert!(java.contains(initializer), "{java}");
}

#[test]
fn worker_rejects_text_and_truncated_bytecode_without_producing_source() {
    let directory = tempfile::tempdir().unwrap();
    let input = directory.path().join("损坏.class");
    let bytes = fs::read(fixture("Score.class")).unwrap();
    for invalid in [b"class Broken {}".as_slice(), &bytes[..13]] {
        fs::write(&input, invalid).unwrap();
        let output = run_worker(&input);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.is_empty());
        assert_eq!(fs::read(&input).unwrap(), invalid);
    }
}
