import { spawn } from "node:child_process";
import process from "node:process";

export type SlopdetectorFramework =
	| "astro"
	| "expo"
	| "nuxt"
	| "sveltekit"
	| "vite"
	| "tanstack-start"
	| "redwoodsdk"
	| "t3";

type SlopdetectorAdapterCommand = "ci" | "scan";

export interface SlopdetectorRunRequest {
	framework: SlopdetectorFramework;
	bin: string;
	args: string[];
	cwd: string;
	env: NodeJS.ProcessEnv;
}

export interface SlopdetectorRunResult {
	command: string;
	args: string[];
	exitCode: number | null;
	signal: NodeJS.Signals | null;
	skipped: boolean;
}

type SlopdetectorRunner = (request: SlopdetectorRunRequest) => SlopdetectorRunResult | Promise<SlopdetectorRunResult>;

export interface SlopdetectorAdapterOptions {
	/**
	 * Running during a framework build is opt-in so integrations never surprise
	 * local dev servers or production builds.
	 */
	enabled?: boolean;
	command?: SlopdetectorAdapterCommand;
	args?: string[];
	bin?: string;
	cwd?: string;
	env?: NodeJS.ProcessEnv;
	failOnError?: boolean;
	runner?: SlopdetectorRunner;
}

interface SlopdetectorPackageScriptsOptions {
	command?: SlopdetectorAdapterCommand;
	includeAgent?: boolean;
	includeHook?: boolean;
}

const DEFAULT_ARGS: Record<SlopdetectorAdapterCommand, string[]> = {
	ci: ["ci"],
	scan: ["scan"],
};

export const resolveSlopdetectorRunRequest = (
	framework: SlopdetectorFramework,
	options: SlopdetectorAdapterOptions = {},
): SlopdetectorRunRequest => {
	const command = options.command ?? "ci";
	const env = options.env ? { ...process.env, ...options.env } : { ...process.env };
	return {
		framework,
		bin: options.bin ?? "slopdetector",
		args: [...DEFAULT_ARGS[command], ...(options.args ?? [])],
		cwd: options.cwd ?? process.cwd(),
		env,
	};
};

const runSlopdetector = async (request: SlopdetectorRunRequest): Promise<SlopdetectorRunResult> =>
	new Promise((resolve, reject) => {
		const child = spawn(request.bin, request.args, {
			cwd: request.cwd,
			env: request.env,
			stdio: "inherit",
		});

		child.once("error", reject);
		child.on("close", (exitCode, signal) => {
			resolve({
				command: request.bin,
				args: request.args,
				exitCode,
				signal,
				skipped: false,
			});
		});
	});

export const maybeRunSlopdetector = async (
	framework: SlopdetectorFramework,
	options: SlopdetectorAdapterOptions = {},
): Promise<SlopdetectorRunResult> => {
	const request = resolveSlopdetectorRunRequest(framework, options);

	if (options.enabled !== true) {
		return {
			command: request.bin,
			args: request.args,
			exitCode: 0,
			signal: null,
			skipped: true,
		};
	}

	const result = await (options.runner ?? runSlopdetector)(request);
	if (options.failOnError !== false && !result.skipped && result.exitCode !== 0) {
		throw new Error(
			`slopdetector ${request.args.join(" ")} failed for ${framework} with exit code ${String(
				result.exitCode,
			)}`,
		);
	}

	return result;
};

export const createSlopdetectorPackageScripts = (
	_framework: SlopdetectorFramework,
	options: SlopdetectorPackageScriptsOptions = {},
): Record<string, string> => {
	const command = options.command ?? "ci";
	const scripts: Record<string, string> = {
		"slopdetector:scan": "slopdetector scan",
		"slopdetector:ci": `slopdetector ${command}`,
	};

	if (options.includeAgent ?? true) {
		scripts["slopdetector:agent"] = "slopdetector agent";
	}

	if (options.includeHook ?? true) {
		scripts["slopdetector:hook"] = "slopdetector hook install";
	}

	return scripts;
};

export const createSlopdetectorCiWorkflow = (
	packageManagerCommand = "slopdetector ci",
): string =>
	[
		"name: slopdetector",
		"",
		"on:",
		"  pull_request:",
		"  push:",
		"    branches: [main]",
		"",
		"jobs:",
		"  quality-gate:",
		"    runs-on: ubuntu-latest",
		"    steps:",
		"      - uses: actions/checkout@v4",
		`      - run: ${packageManagerCommand}`,
		"",
	].join("\n");
