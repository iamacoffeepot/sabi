//! Module-level assembly (`global_asm!`): the one shape the program takes, and it carries nothing for it.
//!
//! A unit of Cranelift IR has no place for assembly text and the pipeline has no assembler, so `global_asm!` is
//! refused. The one item the libraries need on a WASM target is the definition of the exception tag in
//! `library/unwind/src/wasm.rs`, compiled only for `panic = "unwind"`:
//!
//! ```text
//! .globl __cpp_exception
//! .tagtype __cpp_exception i32
//! __cpp_exception:
//! ```
//!
//! Team emit defines that tag, weakly, in every object that throws (its patch on clif-to-wasm), so the item needs
//! no place in a unit: it is recognised here and dropped. Anything else in the text keeps the item refused, so
//! that no assembly is ever dropped unseen.

use rustc_ast::InlineAsmTemplatePiece;
use rustc_hir::{ItemId, ItemKind};
use rustc_middle::ty::TyCtxt;

/// The tag LLVM's WASM exception handling throws and catches on, and the only one team emit defines.
const EXCEPTION_TAG: &str = "__cpp_exception";

/// Whether a `global_asm!` item does nothing but define the WASM exception tag of the target.
pub fn only_defines_exception_tag(tcx: TyCtxt<'_>, item_id: ItemId) -> bool {
    let ItemKind::GlobalAsm { asm, .. } = tcx.hir_item(item_id).kind else { return false };
    // The tag carries the exception pointer.
    let pointer_type = match tcx.sess.target.pointer_width {
        32 => "i32",
        64 => "i64",
        _ => return false,
    };
    if !tcx.sess.target.is_like_wasm || !asm.operands.is_empty() {
        return false;
    }
    let mut text = String::new();
    for piece in asm.template {
        match piece {
            InlineAsmTemplatePiece::String(part) => text.push_str(part),
            InlineAsmTemplatePiece::Placeholder { .. } => return false,
        }
    }
    is_exception_tag_definition(&text, pointer_type)
}

/// Whether assembly text is exactly the three lines that define the exception tag with one parameter of the
/// given type, in any order and with any spacing.
fn is_exception_tag_definition(text: &str, pointer_type: &str) -> bool {
    let mut lines: Vec<String> = text
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| !line.is_empty())
        .collect();
    lines.sort();
    let mut definition =
        [format!(".globl {EXCEPTION_TAG}"), format!(".tagtype {EXCEPTION_TAG} {pointer_type}"), format!("{EXCEPTION_TAG}:")];
    definition.sort();
    lines == definition
}

#[cfg(test)]
mod tests {
    use super::is_exception_tag_definition;

    /// The text of `library/unwind/src/wasm.rs` on a 32-bit WASM target, as the template joins it.
    const LIBRARY_TEXT: &str = ".globl __cpp_exception\n.tagtype __cpp_exception i32\n__cpp_exception:";

    /// Would catch the library's own item being refused, which stops every `panic=unwind` build of `unwind`.
    #[test]
    fn the_definition_in_the_unwind_library_is_taken() {
        assert!(is_exception_tag_definition(LIBRARY_TEXT, "i32"));
        assert!(is_exception_tag_definition("\t.globl   __cpp_exception\n\n  .tagtype __cpp_exception i32\n__cpp_exception:\n", "i32"));
    }

    /// Would catch assembly being dropped unseen: the item is carried as nothing, so one more line than the
    /// definition must keep it refused.
    #[test]
    fn text_that_does_more_than_define_the_tag_is_not_taken() {
        assert!(!is_exception_tag_definition(&format!("{LIBRARY_TEXT}\nnop"), "i32"));
        assert!(!is_exception_tag_definition(&format!("{LIBRARY_TEXT}\n.globl other"), "i32"));
        assert!(!is_exception_tag_definition(".globl __cpp_exception\n__cpp_exception:", "i32"));
        assert!(!is_exception_tag_definition("", "i32"));
    }

    /// Would catch a tag of another name or another payload passing as the one team emit defines.
    #[test]
    fn another_tag_or_another_payload_is_not_taken() {
        assert!(!is_exception_tag_definition(".globl __c_longjmp\n.tagtype __c_longjmp i32\n__c_longjmp:", "i32"));
        assert!(!is_exception_tag_definition(LIBRARY_TEXT, "i64"));
        assert!(!is_exception_tag_definition(".globl __cpp_exception\n.tagtype __cpp_exception i32 i32\n__cpp_exception:", "i32"));
    }
}
