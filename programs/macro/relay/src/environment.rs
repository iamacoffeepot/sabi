//! The compiler's environment, as the request of one expansion carries it (`TokensRequest.environment`).
//!
//! Natively a proc macro runs in the compiler's process, so a macro's own `std::env::var`, and the bridge's tracked
//! read, which also happens on the macro's side (`library/proc_macro/src/lib.rs`, `tracked::env_var`), see what the
//! compiler's process has at the call. The relay runs in that process: it reads the environment when an expansion
//! starts, and the host starts the macro program with exactly those variables. For an analyse that is a program
//! the process holds what `Options.environment` said and nothing of any host.

use std::ffi::OsString;

use wasm_rustc_macro_abi::step::EnvironmentVariable;

/// The environment of this process now, as the one list the contract accepts for it.
pub(crate) fn of_this_process() -> Vec<EnvironmentVariable> {
    listed(std::env::vars_os())
}

/// The pairs as the contract's list: sorted by the bytes of the name, each name once.
///
/// A pair the contract cannot carry is left out: a name or value that is not UTF-8, an empty name, or a name with
/// `=` in it. Natively the macro would see such a variable; `EXCLUSIONS.md` records the difference. Of two pairs
/// with one name the first is kept, which is the one a read by name finds.
fn listed(pairs: impl Iterator<Item = (OsString, OsString)>) -> Vec<EnvironmentVariable> {
    let mut variables: Vec<EnvironmentVariable> = Vec::new();

    for (name, value) in pairs {
        let (Ok(name), Ok(value)) = (name.into_string(), value.into_string()) else { continue };
        let nameable = !name.is_empty() && !name.contains(['=', '\0']) && !value.contains('\0');
        let repeated = variables.iter().any(|variable| variable.name == name);
        if nameable && !repeated {
            variables.push(EnvironmentVariable { name, value });
        }
    }

    variables.sort_by(|first, second| first.name.as_bytes().cmp(second.name.as_bytes()));
    variables
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    use wasm_rustc_macro_abi::step::{TokensRequest, frame};

    use super::listed;

    fn pair(name: &str, value: &str) -> (OsString, OsString) {
        (OsString::from(name), OsString::from(value))
    }

    fn request_with(pairs: Vec<(OsString, OsString)>) -> TokensRequest {
        TokensRequest { macro_index: 0, force_show_panics: false, buffer: Vec::new(), environment: listed(pairs.into_iter()) }
    }

    /// Bug caught: a list in the order the process holds its variables, or with a name twice, is refused by the
    /// contract when the request is framed, and then every expansion of the compilation fails at its first frame.
    #[test]
    fn a_process_environment_in_any_order_makes_a_request_the_contract_accepts() {
        let request = request_with(vec![pair("b", "2"), pair("a", "first"), pair("B", "3"), pair("a", "second")]);

        let listed: Vec<(&str, &str)> =
            request.environment.iter().map(|variable| (variable.name.as_str(), variable.value.as_str())).collect();
        assert_eq!(listed, [("B", "3"), ("a", "first"), ("b", "2")]);
        assert!(frame(&request).is_ok());
    }

    /// Bug caught: one variable the contract cannot carry (a value that is not UTF-8, a name with `=`) makes the
    /// whole request unframeable, or takes the variables after it with it.
    #[test]
    fn a_variable_the_contract_cannot_carry_is_left_out_and_the_others_arrive() {
        let not_text = (OsString::from("NOT_TEXT"), OsString::from_vec(vec![0xff, 0xfe]));
        let request = request_with(vec![not_text, pair("=C:", "drive"), pair("", "nameless"), pair("KEPT", "yes")]);

        let names: Vec<&str> = request.environment.iter().map(|variable| variable.name.as_str()).collect();
        assert_eq!(names, ["KEPT"]);
        assert!(frame(&request).is_ok());
    }
}
