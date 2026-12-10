import { execFile } from "node:child_process";
import { accessSync, constants } from "node:fs";
import { delimiter, isAbsolute, join, relative, resolve } from "node:path";
import * as vscode from "vscode";

interface SlopdetectorDiagnostic {
	filePath: string;
	engine: string;
	rule: string;
	severity: "error" | "warning" | "info";
	message: string;
	line: number;
	column: number;
	fixable: boolean;
}

interface SlopdetectorEnvelope {
	schemaVersion: string;
	score: number | null;
	diagnostics: SlopdetectorDiagnostic[];
	summary: {
		errors: number;
		warnings: number;
		fixable: number;
		files: number;
	};
}

interface ScanOutcome {
	envelope: SlopdetectorEnvelope;
	stderr: string;
}

class SlopdetectorNotInstalledError extends Error {}
class UnsafeCliPathError extends Error {}

const SEVERITY_MAP: Record<SlopdetectorDiagnostic["severity"], vscode.DiagnosticSeverity> = {
	error: vscode.DiagnosticSeverity.Error,
	warning: vscode.DiagnosticSeverity.Warning,
	info: vscode.DiagnosticSeverity.Information,
};

const toSeverity = (severity: SlopdetectorDiagnostic["severity"]): vscode.DiagnosticSeverity =>
	SEVERITY_MAP[severity] ?? vscode.DiagnosticSeverity.Warning;

const DEFAULT_CLI = "slopdetector";

const getConfiguredCliPath = (): string => {
	const inspected = vscode.workspace.getConfiguration("slopdetector").inspect<string>("path");
	return inspected?.globalValue ?? inspected?.defaultValue ?? DEFAULT_CLI;
};

const isPathLike = (command: string): boolean =>
	isAbsolute(command) || command.includes("/") || command.includes("\\");

const candidateNames = (command: string): string[] => {
	if (process.platform !== "win32") {
		return [command];
	}
	const hasExtension = /\.[^\\/]+$/.test(command);
	if (hasExtension) {
		return [command];
	}
	const extensions = (process.env.PATHEXT ?? ".COM;.EXE;.BAT;.CMD")
		.split(";")
		.filter(Boolean);
	return [command, ...extensions.map((extension) => `${command}${extension.toLowerCase()}`)];
};

const canExecute = (filePath: string): boolean => {
	try {
		accessSync(filePath, process.platform === "win32" ? constants.F_OK : constants.X_OK);
		return true;
	} catch {
		return false;
	}
};

const resolveCliPath = (command: string): string | undefined => {
	if (isPathLike(command)) {
		return isAbsolute(command) ? command : undefined;
	}
	for (const directory of (process.env.PATH ?? "").split(delimiter)) {
		if (!directory || directory === "." || !isAbsolute(directory)) {
			continue;
		}
		for (const candidate of candidateNames(command)) {
			const filePath = join(directory, candidate);
			if (canExecute(filePath)) {
				return filePath;
			}
		}
	}
	return undefined;
};

const getCliPath = (): string => {
	const configuredPath = getConfiguredCliPath().trim();
	if (!configuredPath) {
		throw new SlopdetectorNotInstalledError("slopdetector CLI path is empty");
	}
	const resolvedPath = resolveCliPath(configuredPath);
	if (!resolvedPath) {
		if (isPathLike(configuredPath)) {
			throw new UnsafeCliPathError("slopdetector.path must be an absolute path or a command on PATH");
		}
		throw new SlopdetectorNotInstalledError("slopdetector CLI not found on PATH");
	}
	return resolvedPath;
};

const isMissingBinary = (error: NodeJS.ErrnoException): boolean =>
	error.code === "ENOENT" || /not found|not recognized/i.test(error.message);

const runScan = (cwd: string, include?: string): Promise<ScanOutcome> =>
	new Promise((resolve, reject) => {
		execFile(
			getCliPath(),
			["scan", cwd, "--json", ...(include ? ["--include", include] : [])],
			{ cwd, maxBuffer: 16 * 1024 * 1024 },
			(error, stdout, stderr) => {
				if (error && isMissingBinary(error as NodeJS.ErrnoException)) {
					reject(new SlopdetectorNotInstalledError(error.message));
					return;
				}
				if (!stdout.trim()) {
					reject(new Error(stderr.trim() || (error ? error.message : "slopdetector produced no output")));
					return;
				}
				try {
					const envelope = JSON.parse(stdout) as SlopdetectorEnvelope & { error?: string };
                    if (!Array.isArray(envelope.diagnostics) || !envelope.summary) {
                        reject(new Error(envelope.error || "Unexpected slopdetector report"));
                        return;
                    }
                    resolve({ envelope, stderr });
				} catch {
					reject(new Error("Failed to parse slopdetector JSON output"));
				}
			},
		);
	});

const toDiagnostic = (finding: SlopdetectorDiagnostic): vscode.Diagnostic => {
	const line = Math.max(0, finding.line - 1);
	const column = Math.max(0, finding.column - 1);
	const range = new vscode.Range(line, column, line, column + 1);
	const diagnostic = new vscode.Diagnostic(range, finding.message, toSeverity(finding.severity));
	diagnostic.source = "slopdetector";
	diagnostic.code = finding.rule;
	return diagnostic;
};

const publishDiagnostics = (
	collection: vscode.DiagnosticCollection,
	envelope: SlopdetectorEnvelope,
    cwd: string,
	scopedFile?: vscode.Uri,
): void => {
	if (scopedFile) {
		collection.set(scopedFile, envelope.diagnostics
            .filter((finding) => resolve(cwd, finding.filePath) === scopedFile.fsPath)
            .map(toDiagnostic));
		return;
	}
	collection.clear();
	const byFile = new Map<string, vscode.Diagnostic[]>();
	for (const finding of envelope.diagnostics) {
		const existing = byFile.get(finding.filePath) ?? [];
		existing.push(toDiagnostic(finding));
		byFile.set(finding.filePath, existing);
	}
	for (const [filePath, diagnostics] of byFile) {
		collection.set(vscode.Uri.file(resolve(cwd, filePath)), diagnostics);
	}
};

const updateStatusBar = (item: vscode.StatusBarItem, envelope: SlopdetectorEnvelope): void => {
	item.text = envelope.score === null ? "$(shield) slopdetector" : `$(shield) slopdetector ${envelope.score}/100`;
	item.tooltip = `${envelope.summary.errors} errors, ${envelope.summary.warnings} warnings (${envelope.summary.fixable} fixable)`;
	item.show();
};

const reportFailure = (error: unknown, status: vscode.StatusBarItem): void => {
	if (error instanceof SlopdetectorNotInstalledError) {
		status.text = "$(shield) slopdetector: not installed";
		status.tooltip = "Install the slopdetector CLI: cargo install --path /path/to/slopdetector --locked";
		status.show();
		void vscode.window.showWarningMessage(
			"slopdetector CLI not found. Install it with `cargo install --path /path/to/slopdetector --locked` or set the user-level `slopdetector.path` setting.",
		);
		return;
	}
	if (error instanceof UnsafeCliPathError) {
		status.text = "$(shield) slopdetector: invalid CLI path";
		status.tooltip = error.message;
		status.show();
		void vscode.window.showWarningMessage(error.message);
		return;
	}
	const message = error instanceof Error ? error.message : String(error);
	void vscode.window.showErrorMessage(`slopdetector scan failed: ${message}`);
};

const scan = async (
	target: string,
	cwd: string,
	collection: vscode.DiagnosticCollection,
	status: vscode.StatusBarItem,
	scopedFile?: vscode.Uri,
): Promise<void> => {
	try {
		const include = scopedFile ? relative(cwd, target).split("\\").join("/") : undefined;
        const { envelope } = await runScan(cwd, include);
        publishDiagnostics(collection, envelope, cwd, scopedFile);
		updateStatusBar(status, envelope);
	} catch (error) {
		reportFailure(error, status);
	}
};

const workspaceRoot = (uri?: vscode.Uri): vscode.WorkspaceFolder | undefined => {
	if (uri) {
		const folder = vscode.workspace.getWorkspaceFolder(uri);
		if (folder) {
			return folder;
		}
	}
	return vscode.workspace.workspaceFolders?.[0];
};

export const activate = (context: vscode.ExtensionContext): void => {
	const collection = vscode.languages.createDiagnosticCollection("slopdetector");
	const status = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 0);
	status.command = "slopdetector.scanWorkspace";
	context.subscriptions.push(collection, status);

	const scanWorkspace = (): void => {
		const folder = workspaceRoot();
		if (!folder) {
			void vscode.window.showInformationMessage("slopdetector: open a folder to scan.");
			return;
		}
		void scan(folder.uri.fsPath, folder.uri.fsPath, collection, status);
	};

	const scanDocument = (document: vscode.TextDocument): void => {
		if (document.uri.scheme !== "file") {
			return;
		}
		const folder = workspaceRoot(document.uri);
		const cwd = folder ? folder.uri.fsPath : document.uri.fsPath;
		void scan(document.uri.fsPath, cwd, collection, status, document.uri);
	};

	context.subscriptions.push(
		vscode.commands.registerCommand("slopdetector.scanWorkspace", scanWorkspace),
		vscode.workspace.onDidSaveTextDocument((document) => {
			if (vscode.workspace.getConfiguration("slopdetector").get<boolean>("scanOnSave", true)) {
				scanDocument(document);
			}
		}),
	);

	scanWorkspace();
};

export const deactivate = (): void => {};
