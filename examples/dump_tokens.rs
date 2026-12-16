// Debugging aid: dump a file's tokens the way PyYAML would, to diff
// against PyYAML's own when a yaml[*] rule disagrees with yamllint.
//
//     cargo run --example dump_tokens -- FILE...
use yaml_rust2::scanner::TokenType;
fn name(t: &TokenType) -> &'static str {
    match t {
        TokenType::StreamStart(_) => "StreamStart",
        TokenType::StreamEnd => "StreamEnd",
        TokenType::VersionDirective(..) | TokenType::TagDirective(..) => "Directive",
        TokenType::DocumentStart => "DocumentStart",
        TokenType::DocumentEnd => "DocumentEnd",
        TokenType::BlockSequenceStart => "BlockSequenceStart",
        TokenType::BlockMappingStart => "BlockMappingStart",
        TokenType::BlockEnd => "BlockEnd",
        TokenType::FlowSequenceStart => "FlowSequenceStart",
        TokenType::FlowSequenceEnd => "FlowSequenceEnd",
        TokenType::FlowMappingStart => "FlowMappingStart",
        TokenType::FlowMappingEnd => "FlowMappingEnd",
        TokenType::BlockEntry => "BlockEntry",
        TokenType::FlowEntry => "FlowEntry",
        TokenType::Key => "Key",
        TokenType::Value => "Value",
        TokenType::Alias(_) => "Alias",
        TokenType::Anchor(_) => "Anchor",
        TokenType::Tag(..) => "Tag",
        TokenType::Scalar(..) => "Scalar",
    }
}
fn main() {
    for path in std::env::args().skip(1) {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text).to_string();
        match alint::yaml::tokens::scan(&text) {
            None => println!("{path} ERROR"),
            Some(s) => {
                for t in &s.tokens {
                    println!(
                        "{path} {} {}:{}:{}-{}:{}:{}",
                        name(&t.ty),
                        t.start.line,
                        t.start.column,
                        t.start.pointer,
                        t.end.line,
                        t.end.column,
                        t.end.pointer
                    );
                }
            }
        }
    }
}
