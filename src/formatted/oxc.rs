//! JavaScript, style sheets and HTML, laid out by Oxc. Its parsers call
//! themselves for everything that is nested, so a file made for it can use up
//! the stack, which ends the whole program. They run in a process of their own.
use crate::{json::input::Problem, language::Language, process};
use anyhow::{Context, Result, bail};
use oxc_allocator::Allocator;
use oxc_diagnostics::OxcDiagnostic;
use oxc_formatter::{
    JsEmbeddedIn, JsFormatOptions, JsRoot, ProgramLayout, ProgramSemicolons, Source, SourceType,
};
use oxc_formatter_core::{
    DispatchRequest, DispatchResponse, FormatSession, InputKind, SessionServices,
};
use oxc_formatter_css::{CssFormatOptions, CssVariant};
use oxc_formatter_htmlish::{HtmlishFormatOptions, HtmlishVariant, JsAsModule};
use std::{
    io::{self, Read, Write},
    path::PathBuf,
    sync::Arc,
    thread,
};

pub const FLAG: &str = "--format";
// Enough for what programs write, such as a long chain of conditions.
const STACK: usize = 256 << 20;

#[derive(Clone, Copy)]
enum Kind {
    Script(SourceType),
    Style(CssVariant),
    Page(HtmlishVariant),
}

fn kind(language: &str) -> Option<Kind> {
    Some(match language {
        "JavaScript" | "JSX" => Kind::Script(SourceType::unambiguous().with_jsx(true)),
        "TypeScript" => Kind::Script(SourceType::ts()),
        "TSX" => Kind::Script(SourceType::tsx()),
        "CSS" => Kind::Style(CssVariant::Css),
        "SCSS" => Kind::Style(CssVariant::Scss),
        "LESS" => Kind::Style(CssVariant::Less),
        "HTML" => Kind::Page(HtmlishVariant::Html),
        "Vue" => Kind::Page(HtmlishVariant::Vue),
        "Svelte" => Kind::Page(HtmlishVariant::Svelte),
        _ => return None,
    })
}

pub fn reads(language: Language) -> bool {
    kind(language.0).is_some()
}

pub fn pretty(raw: &str, language: Language, cancel: &dyn Fn() -> bool) -> Result<String> {
    let mut command = process::command(itself()?);
    command.args([FLAG, language.0]);
    let output = process::collect(&mut command, Some(raw.into()), u64::MAX, cancel)?;
    if output.status.success() {
        return Ok(String::from_utf8(output.stdout)?);
    }
    let said = String::from_utf8_lossy(&output.stderr);
    if output.status.code() == Some(1)
        && let Some((line, message)) = said.split_once('\t')
        && let Ok(line) = line.parse()
    {
        bail!(Problem::on(line, message));
    }
    bail!("The formatter stopped ({}): {}", output.status, said.trim());
}

// An update can have replaced the file since this program started.
fn itself() -> Result<PathBuf> {
    if cfg!(target_os = "linux") {
        return Ok("/proc/self/exe".into());
    }
    std::env::current_exe().context("Cannot find the program itself to format with")
}

/// What that process does: one file from the standard input to the output.
pub fn serve(language: &str) -> Result<()> {
    leave_no_dump()?;
    let mut text = String::new();
    io::stdin().read_to_string(&mut text)?;
    let kind = kind(language).with_context(|| format!("Cannot format {language}"))?;
    let run = move || match format(&text, kind) {
        Ok(text) => io::stdout().write_all(text.as_bytes()).map_err(Into::into),
        Err(error) => {
            let (line, message) = place(&text, &error);
            eprint!("{line}\t{message}");
            std::process::exit(1);
        }
    };
    let thread = thread::Builder::new().stack_size(STACK).spawn(run)?;
    match thread.join() {
        Ok(result) => result,
        // It has said why.
        Err(_) => std::process::exit(2),
    }
}

// The file can come from an encrypted archive. A crash must not write what is in
// memory to the disk.
fn leave_no_dump() -> Result<()> {
    #[cfg(target_os = "linux")]
    rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)?;
    #[cfg(unix)]
    {
        use rustix::process::{Resource, Rlimit, setrlimit};
        let none = Rlimit {
            current: Some(0),
            maximum: Some(0),
        };
        setrlimit(Resource::Core, none)?;
    }
    Ok(())
}

fn place(text: &str, error: &OxcDiagnostic) -> (usize, String) {
    let label = error.labels.first();
    let at = label
        .map_or(0, |label| label.offset() as usize)
        .min(text.len());
    let line = text.as_bytes()[..at]
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
        + 1;
    let parts = [
        Some(error.message.to_string()),
        label.and_then(|label| Some(label.label()?.to_owned())),
        error.help.as_ref().map(ToString::to_string),
    ];
    let parts: Vec<_> = parts.into_iter().flatten().collect();
    (line, parts.join(" · "))
}

fn format(text: &str, kind: Kind) -> Result<String, OxcDiagnostic> {
    let arena = Allocator::new();
    let printed = match kind {
        Kind::Script(kind) => {
            let source = Source::from_str(text, kind, &arena);
            let result = oxc_formatter::format(source, JsFormatOptions::default()).result;
            result?.print()
        }
        Kind::Style(variant) => {
            let options = CssFormatOptions {
                variant,
                ..Default::default()
            };
            oxc_formatter_css::format(&arena, text, options)?.print()
        }
        Kind::Page(variant) => {
            let options = HtmlishFormatOptions {
                variant,
                ..Default::default()
            };
            let services = SessionServices {
                dispatcher: Some(Arc::new(embedded)),
                ..Default::default()
            };
            let session = FormatSession::with_services(&arena, InputKind::PhysicalFile, services);
            oxc_formatter_htmlish::format_with_session(&session, text, options)?.print()
        }
    };
    let printed = printed.map_err(|error| OxcDiagnostic::error(error.to_string()))?;
    Ok(printed.into_code())
}

// Scripts and styles in a page. Whatever else it asks for, and what has errors,
// stays as it is written.
fn embedded<'a>(
    session: &FormatSession<'a>,
    request: DispatchRequest<'a, '_>,
) -> Result<DispatchResponse<'a>, String> {
    let module = request.parent_context_as::<JsAsModule>().is_some();
    if request.parent_context.is_some() && !module {
        return Ok(DispatchResponse::PreserveOriginal);
    }
    let formatted = match request.language {
        "css" | "scss" | "less" => {
            let variant = match request.language {
                "scss" => CssVariant::Scss,
                "less" => CssVariant::Less,
                _ => CssVariant::Css,
            };
            let options = CssFormatOptions {
                variant,
                ..Default::default()
            };
            oxc_formatter_css::format_to_ir(session, request.text, options, None).ok()
        }
        language => {
            let Ok(kind) = SourceType::from_extension(language) else {
                return Ok(DispatchResponse::PreserveOriginal);
            };
            let root = JsRoot::Program {
                semicolons: ProgramSemicolons::AsOptions,
                layout: ProgramLayout::Bare,
            };
            oxc_formatter::format_to_ir(
                session,
                request.text,
                kind.with_module(module),
                JsFormatOptions::default(),
                root,
                JsEmbeddedIn::default(),
                request.preformatted,
            )
            .ok()
        }
    };
    Ok(formatted.map_or(
        DispatchResponse::PreserveOriginal,
        DispatchResponse::Formatted,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pretty(language: &str, text: &str) -> Result<String, (usize, String)> {
        format(text, kind(language).unwrap()).map_err(|error| place(text, &error))
    }

    #[test]
    fn minified_code_is_spread_over_lines() {
        for (language, raw, expected) in [
            (
                "JavaScript",
                "if(a)b(),c=/[/;]}/;else{for(;;);}",
                "if (a) (b(), (c = /[/;]}/));\nelse {\n  for (;;);\n}\n",
            ),
            (
                "TSX",
                "const a=<T,>(b:T)=><i>{b as any}</i>",
                "const a = <T,>(b: T) => <i>{b as any}</i>;\n",
            ),
            (
                "CSS",
                "a,b>c{color:red;background:url(a;b)}",
                "a,\nb > c {\n  color: red;\n  background: url(a;b);\n}\n",
            ),
            (
                "SCSS",
                "a{&:b{c:$d}// e\n}",
                "a {\n  &:b {\n    c: $d;\n  } // e\n}\n",
            ),
            (
                "HTML",
                "<div><p>a <b>c</b></p><script>d(1)</script><style>e{f:g}</style></div>",
                "<div>\n  <p>a <b>c</b></p>\n  <script>\n    d(1);\n  </script>\n  <style>\n    \
                    e {\n      f: g;\n    }\n  </style>\n</div>\n",
            ),
        ] {
            assert_eq!(pretty(language, raw).as_deref(), Ok(expected), "{language}");
        }
    }

    #[test]
    fn an_error_names_the_line() {
        for (language, text) in [
            ("JavaScript", "a;\nb c d"),
            ("CSS", "a{}\nb{c:d"),
            ("HTML", "<p></p>\n<b"),
        ] {
            assert_eq!(pretty(language, text).unwrap_err().0, 2, "{language}");
        }
    }
}
