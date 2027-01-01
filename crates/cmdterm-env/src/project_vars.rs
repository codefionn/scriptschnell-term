//! The variables of a project that another machine keeps.
//!
//! A terminal of a project that a desktop shares gets that desktop's
//! variables. The client does not know their values: it sets
//! [`PROJECT_VARS_VAR`] to a [`ProjectVars`], and the desktop's server puts
//! the project's variables in its place before it starts the command.

use std::ffi::OsString;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// The variable that holds a [`ProjectVars`]. No command sees it: the
/// server of the machine that keeps the variables takes it out.
pub const PROJECT_VARS_VAR: &str = "CMDTERM_PROJECT_VARS";

/// Whose variables a command gets, as JSON in [`PROJECT_VARS_VAR`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectVars {
    /// The project's root on its machine.
    pub project: PathBuf,
    pub worktree: PathBuf,
    /// The names of the variables as far as the client knows them. A
    /// container engine passes a command only the ones it is told to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<String>,
}

impl ProjectVars {
    /// The name and value to set on a command.
    pub fn to_var(&self) -> (String, String) {
        // Only a path that is not UTF-8 does not serialize. The server
        // refuses the empty value then.
        let value = serde_json::to_string(self).unwrap_or_default();
        (PROJECT_VARS_VAR.to_owned(), value)
    }

    /// Takes the variable out of `vars`. An error when it holds none.
    pub fn take(vars: &mut Vec<(String, String)>) -> Option<Result<Self, String>> {
        let at = vars.iter().position(|(key, _)| key == PROJECT_VARS_VAR)?;
        let (_, value) = vars.remove(at);
        Some(serde_json::from_str(&value).map_err(|e| format!("{PROJECT_VARS_VAR}: {e}")))
    }

    /// The names in `value` of a variable called `key`, when that is
    /// [`PROJECT_VARS_VAR`].
    pub(crate) fn names(key: &OsString, value: &OsString) -> Option<Vec<String>> {
        if key != PROJECT_VARS_VAR {
            return None;
        }
        let vars = serde_json::from_str::<Self>(&value.to_string_lossy());
        Some(vars.map(|vars| vars.names).unwrap_or_default())
    }
}
