import {
	type SlopdetectorAdapterOptions,
	type SlopdetectorRunResult,
	createSlopdetectorCiWorkflow,
	createSlopdetectorPackageScripts,
	maybeRunSlopdetector,
} from "./core.js";

type NuxtHookName = "build:before" | "nitro:build:before";

export interface NuxtLike {
	hook?: (name: NuxtHookName, callback: () => Promise<void>) => void;
	options?: {
		runtimeConfig?: Record<string, unknown>;
	};
}

export interface SlopdetectorNuxtOptions extends SlopdetectorAdapterOptions {
	runOnBuild?: boolean;
	hook?: NuxtHookName;
}

export interface NuxtModuleLike {
	meta: {
		name: string;
		configKey: string;
	};
	defaults: SlopdetectorNuxtOptions;
	setup: (options: SlopdetectorNuxtOptions, nuxt: NuxtLike) => void | Promise<void>;
}

const DEFAULTS: SlopdetectorNuxtOptions = {
	command: "ci",
	enabled: false,
	failOnError: true,
	hook: "build:before",
};

export const createNuxtSlopdetectorScripts = (): Record<string, string> =>
	createSlopdetectorPackageScripts("nuxt");

export const createNuxtSlopdetectorWorkflow = (): string => createSlopdetectorCiWorkflow();

export const runNuxtSlopdetector = async (options: SlopdetectorNuxtOptions = {}): Promise<SlopdetectorRunResult> =>
	maybeRunSlopdetector("nuxt", {
		...options,
		enabled: options.enabled ?? options.runOnBuild ?? false,
	});

export const createSlopdetectorNuxtModule = (defaults: SlopdetectorNuxtOptions = {}): NuxtModuleLike => ({
	meta: {
		name: "slopdetector/nuxt",
		configKey: "slopdetector",
	},
	defaults: { ...DEFAULTS, ...defaults },
	setup(options, nuxt) {
		const merged = { ...DEFAULTS, ...defaults, ...options };
		nuxt.hook?.(merged.hook ?? "build:before", async () => {
			await runNuxtSlopdetector(merged);
		});
	},
});

export default createSlopdetectorNuxtModule();
