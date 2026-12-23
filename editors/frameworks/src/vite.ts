import {
	type StatixAdapterOptions,
	type StatixFramework,
	type StatixRunResult,
	createStatixCiWorkflow,
	createStatixPackageScripts,
	maybeRunStatix,
} from "./core.js";

type ViteApply = "serve" | "build";

export interface VitePluginLike {
	name: string;
	apply?: ViteApply;
	buildStart?: () => Promise<void>;
	closeBundle?: () => Promise<void>;
}

export interface StatixViteOptions extends StatixAdapterOptions {
	framework?: Extract<
		StatixFramework,
		"vite" | "tanstack-start" | "redwoodsdk" | "t3" | "sveltekit"
	>;
	runOnBuild?: boolean;
	hook?: "buildStart" | "closeBundle";
}

export const createViteStatixScripts = (
	framework: StatixViteOptions["framework"] = "vite",
): Record<string, string> => {
	const scripts = createStatixPackageScripts(framework);
	scripts["statix:build-gate"] = "statix ci --changes";
	return scripts;
};

export const createViteStatixWorkflow = (): string => createStatixCiWorkflow();

export const runViteStatix = async (options: StatixViteOptions = {}): Promise<StatixRunResult> => {
	const framework = options.framework ?? "vite";
	return maybeRunStatix(framework, {
		...options,
		enabled: options.enabled ?? options.runOnBuild ?? false,
	});
};

const statixVite = (options: StatixViteOptions = {}): VitePluginLike => {
	const hook = options.hook ?? "closeBundle";
	const run = async () => {
		await runViteStatix(options);
	};

	return {
		name: "statix:vite",
		apply: "build",
		...(hook === "buildStart" ? { buildStart: run } : { closeBundle: run }),
	};
};

export default statixVite;
