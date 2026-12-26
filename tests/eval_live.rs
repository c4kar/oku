use oku::config::Config;
use oku::eval::{EvalOptions, format_eval_report, run_eval_case};

fn run_single(case_id: &str) {
    let cfg = Config::resolve();
    assert!(cfg.omp_bin.is_some(), "omp binary must be installed to run live evals");
    let opts = EvalOptions {
        model: std::env::var("OKU_EVAL_MODEL").ok().filter(|s| !s.is_empty()),
        thinking: std::env::var("OKU_EVAL_THINKING").ok().filter(|s| !s.is_empty()),
        trace_dir: std::env::var("OKU_EVAL_TRACE_DIR")
            .ok()
            .filter(|s| !s.is_empty())
            .map(Into::into),
    };
    let result = run_eval_case(&cfg, case_id, &opts);
    eprintln!("{}", format_eval_report(std::slice::from_ref(&result)));
    assert!(result.passed, "live eval `{case_id}` failed: {result:?}");
}

#[test]
#[ignore = "requires live omp + configured provider credentials"]
fn live_probe_vague_topic() {
    run_single("probe_vague_topic");
}

#[test]
#[ignore = "requires live omp + configured provider credentials"]
fn live_probe_tr_handoff_and_plan() {
    run_single("probe_tr_handoff_and_plan");
}

#[test]
#[ignore = "requires live omp + configured provider credentials"]
fn live_teach_predict_then_check() {
    run_single("teach_predict_then_check");
}

#[test]
#[ignore = "requires live omp + configured provider credentials"]
fn live_teach_explain_grading() {
    run_single("teach_explain_grading");
}

#[test]
#[ignore = "requires live omp + configured provider credentials"]
fn live_practice_hint_ladder_and_pause() {
    run_single("practice_hint_ladder_and_pause");
}

#[test]
#[ignore = "requires live omp + configured provider credentials"]
fn live_smol_extract() {
    run_single("smol_extract_live");
}
