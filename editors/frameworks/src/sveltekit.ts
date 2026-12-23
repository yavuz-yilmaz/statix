import {
	type StatixRunResult,
	createStatixCiWorkflow,
	createStatixPackageScripts,
} from "./core.js";
import statixVite, { type StatixViteOptions, type VitePluginLike, runViteStatix } from "./vite.js";

export type StatixSvelteKitOptions = Omit<StatixViteOptions, "framework">;

export const createSvelteKitStatixScripts = (): Record<string, string> =>
	createStatixPackageScripts("sveltekit");

export const createSvelteKitStatixWorkflow = (): string => createStatixCiWorkflow();

export const runSvelteKitStatix = async (
	options: StatixSvelteKitOptions = {},
): Promise<StatixRunResult> => runViteStatix({ ...options, framework: "sveltekit" });

const statixSvelteKit = (options: StatixSvelteKitOptions = {}): VitePluginLike =>
	statixVite({ ...options, framework: "sveltekit" });

export default statixSvelteKit;
