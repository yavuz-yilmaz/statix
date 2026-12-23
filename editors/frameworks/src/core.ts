import { spawn } from "node:child_process";
import process from "node:process";

export type StatixFramework =
	| "astro"
	| "expo"
	| "nuxt"
	| "sveltekit"
	| "vite"
	| "tanstack-start"
	| "redwoodsdk"
	| "t3";

type StatixAdapterCommand = "ci" | "scan";

export interface StatixRunRequest {
	framework: StatixFramework;
	bin: string;
	args: string[];
	cwd: string;
	env: NodeJS.ProcessEnv;
}

export interface StatixRunResult {
	command: string;
	args: string[];
	exitCode: number | null;
	signal: NodeJS.Signals | null;
	skipped: boolean;
}

type StatixRunner = (request: StatixRunRequest) => StatixRunResult | Promise<StatixRunResult>;

export interface StatixAdapterOptions {
	/**
	 * Running during a framework build is opt-in so integrations never surprise
	 * local dev servers or production builds.
	 */
	enabled?: boolean;
	command?: StatixAdapterCommand;
	args?: string[];
	bin?: string;
	cwd?: string;
	env?: NodeJS.ProcessEnv;
	failOnError?: boolean;
	runner?: StatixRunner;
}

interface StatixPackageScriptsOptions {
	command?: StatixAdapterCommand;
	includeAgent?: boolean;
	includeHook?: boolean;
}

const DEFAULT_ARGS: Record<StatixAdapterCommand, string[]> = {
	ci: ["ci"],
	scan: ["scan"],
};

export const resolveStatixRunRequest = (
	framework: StatixFramework,
	options: StatixAdapterOptions = {},
): StatixRunRequest => {
	const command = options.command ?? "ci";
	const env = options.env ? { ...process.env, ...options.env } : { ...process.env };
	return {
		framework,
		bin: options.bin ?? "statix",
		args: [...DEFAULT_ARGS[command], ...(options.args ?? [])],
		cwd: options.cwd ?? process.cwd(),
		env,
	};
};

const runStatix = async (request: StatixRunRequest): Promise<StatixRunResult> =>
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

export const maybeRunStatix = async (
	framework: StatixFramework,
	options: StatixAdapterOptions = {},
): Promise<StatixRunResult> => {
	const request = resolveStatixRunRequest(framework, options);

	if (options.enabled !== true) {
		return {
			command: request.bin,
			args: request.args,
			exitCode: 0,
			signal: null,
			skipped: true,
		};
	}

	const result = await (options.runner ?? runStatix)(request);
	if (options.failOnError !== false && !result.skipped && result.exitCode !== 0) {
		throw new Error(
			`statix ${request.args.join(" ")} failed for ${framework} with exit code ${String(
				result.exitCode,
			)}`,
		);
	}

	return result;
};

export const createStatixPackageScripts = (
	_framework: StatixFramework,
	options: StatixPackageScriptsOptions = {},
): Record<string, string> => {
	const command = options.command ?? "ci";
	const scripts: Record<string, string> = {
		"statix:scan": "statix scan",
		"statix:ci": `statix ${command}`,
	};

	if (options.includeAgent ?? true) {
		scripts["statix:agent"] = "statix agent";
	}

	if (options.includeHook ?? true) {
		scripts["statix:hook"] = "statix hook install";
	}

	return scripts;
};

export const createStatixCiWorkflow = (
	packageManagerCommand = "statix ci",
): string =>
	[
		"name: statix",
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
