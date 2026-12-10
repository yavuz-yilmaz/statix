import {
	type SlopdetectorRunResult,
	createSlopdetectorCiWorkflow,
	createSlopdetectorPackageScripts,
} from "./core.js";
import slopdetectorVite, { type SlopdetectorViteOptions, type VitePluginLike, runViteSlopdetector } from "./vite.js";

export type SlopdetectorSvelteKitOptions = Omit<SlopdetectorViteOptions, "framework">;

export const createSvelteKitSlopdetectorScripts = (): Record<string, string> =>
	createSlopdetectorPackageScripts("sveltekit");

export const createSvelteKitSlopdetectorWorkflow = (): string => createSlopdetectorCiWorkflow();

export const runSvelteKitSlopdetector = async (
	options: SlopdetectorSvelteKitOptions = {},
): Promise<SlopdetectorRunResult> => runViteSlopdetector({ ...options, framework: "sveltekit" });

const slopdetectorSvelteKit = (options: SlopdetectorSvelteKitOptions = {}): VitePluginLike =>
	slopdetectorVite({ ...options, framework: "sveltekit" });

export default slopdetectorSvelteKit;
