// Debugging aid: run only the yaml rule on FILEs under a given .yamllint,
// printing `path line rule` for comparison with yamllint's output.
//
//     cargo run --example yamllint_check -- .yamllint FILE...
fn main() {
    let mut args = std::env::args().skip(1);
    let yl = args.next().unwrap();
    let mut config = alint::config::Config::default();
    config.yamllint = alint::config::load_yamllint(std::path::Path::new(&yl)).unwrap();
    let rule = alint::rules::REGISTRY
        .iter()
        .copied()
        .find(|r| r.id() == "yaml")
        .unwrap();
    for path in args {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        for v in alint::runner::lint_source(&path, &text, &config, &[rule]) {
            if v.rule.starts_with("yaml[") && v.rule != "yaml[alias-unresolved]" {
                let r = &v.rule[5..v.rule.len() - 1];
                println!("{path} {} {r}", v.span.start.line);
            }
        }
    }
}
