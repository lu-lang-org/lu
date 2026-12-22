const vscode = require("vscode");
const { spawn } = require("child_process");

let lspProc = null;

function activate(context) {
  const cfg = vscode.workspace.getConfiguration("lu");
  const luBin = cfg.get("executablePath", "lu");
  const output = vscode.window.createOutputChannel("Lu LSP");

  const startLsp = () => {
    lspProc = spawn(luBin, ["lsp"], { stdio: ["pipe", "pipe", "pipe"] });
    lspProc.stderr.on("data", (chunk) => output.append(chunk.toString()));
    lspProc.on("exit", (code) => output.appendLine(`lu lsp exited (${code})`));
  };

  startLsp();

  // Register document formatting via `lu fmt --stdout`.
  context.subscriptions.push(
    vscode.languages.registerDocumentFormattingEditProvider("lu", {
      provideDocumentFormattingEdits(document) {
        return new Promise((resolve) => {
          const p = spawn(luBin, ["fmt", "--stdout", document.fileName]);
          let out = "";
          p.stdout.on("data", (d) => (out += d.toString()));
          p.on("close", (code) => {
            if (code !== 0 || !out) return resolve([]);
            const fullRange = new vscode.Range(
              document.positionAt(0),
              document.positionAt(document.getText().length)
            );
            resolve([vscode.TextEdit.replace(fullRange, out)]);
          });
        });
      },
    })
  );
}

function deactivate() {
  if (lspProc) {
    lspProc.kill();
    lspProc = null;
  }
}

module.exports = { activate, deactivate };
