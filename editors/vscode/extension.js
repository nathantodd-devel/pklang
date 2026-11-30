// Starts `pklsp` for pklang files. Highlighting comes from the
// TextMate grammar, refined by the server's semantic tokens.

const { workspace, window } = require('vscode');
const { LanguageClient } = require('vscode-languageclient/node');

let client;

function activate() {
  const command = workspace.getConfiguration('pklang').get('server.path') || 'pklsp';

  client = new LanguageClient(
    'pklang',
    'pklang',
    { command },
    { documentSelector: [{ scheme: 'file', language: 'pklang' }] },
  );

  client.start().catch((error) => {
    window.showErrorMessage(
      `Couldn't start the pklang language server (${command}): ${error.message}. ` +
        'Install it with `cargo install --path .` in the pklang repository, ' +
        'or set `pklang.server.path`.',
    );
  });
}

function deactivate() {
  return client ? client.stop() : undefined;
}

module.exports = { activate, deactivate };
