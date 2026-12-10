import {
	type SlopdetectorAdapterOptions,
	type SlopdetectorFramework,
	type SlopdetectorRunResult,
	createSlopdetectorCiWorkflow,
	createSlopdetectorPackageScripts,
	maybeRunSlopdetector,
} from "./core.js";

type ViteApply = "serve" | "build";

export interface VitePluginLike {
	name: string;
	apply?: ViteApply;
	buildStart?: () => Promise<void>;
	closeBundle?: () => Promise<void>;
}

export interface SlopdetectorViteOptions extends SlopdetectorAdapterOptions {
	framework?: Extract<
		SlopdetectorFramework,
		"vite" | "tanstack-start" | "redwoodsdk" | "t3" | "sveltekit"
	>;
	runOnBuild?: boolean;
	hook?: "buildStart" | "closeBundle";
}

export const createViteSlopdetectorScripts = (
	framework: SlopdetectorViteOptions["framework"] = "vite",
): Record<string, string> => {
	const scripts = createSlopdetectorPackageScripts(framework);
	scripts["slopdetector:build-gate"] = "slopdetector ci --changes";
	return scripts;
};

export const createViteSlopdetectorWorkflow = (): string => createSlopdetectorCiWorkflow();

export const runViteSlopdetector = async (options: SlopdetectorViteOptions = {}): Promise<SlopdetectorRunResult> => {
	const framework = options.framework ?? "vite";
	return maybeRunSlopdetector(framework, {
		...options,
		enabled: options.enabled ?? options.runOnBuild ?? false,
	});
};

const slopdetectorVite = (options: SlopdetectorViteOptions = {}): VitePluginLike => {
	const hook = options.hook ?? "closeBundle";
	const run = async () => {
		await runViteSlopdetector(options);
	};

	return {
		name: "slopdetector:vite",
		apply: "build",
		...(hook === "buildStart" ? { buildStart: run } : { closeBundle: run }),
	};
};

export default slopdetectorVite;
