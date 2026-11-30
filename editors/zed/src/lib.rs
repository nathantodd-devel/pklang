//! Zed extension for pklang: starts `pklsp` for `.pk` files. The
//! grammar and highlighting come from `languages/pklang`.

use zed_extension_api::{self as zed, LanguageServerId, Result};

struct Pklang;

impl zed::Extension for Pklang {
    fn new() -> Self {
        Self
    }

    fn language_server_command(
        &mut self,
        _language_server_id: &LanguageServerId,
        worktree: &zed::Worktree,
    ) -> Result<zed::Command> {
        let command = worktree.which("pklsp").ok_or_else(|| {
            "`pklsp` was not found on the PATH. Install it by running \
             `cargo install --path .` in the pklang repository."
                .to_owned()
        })?;

        Ok(zed::Command {
            command,
            args: Vec::new(),
            env: Vec::new(),
        })
    }
}

zed::register_extension!(Pklang);
