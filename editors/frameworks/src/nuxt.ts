import {
	type StatixAdapterOptions,
	type StatixRunResult,
	createStatixCiWorkflow,
	createStatixPackageScripts,
	maybeRunStatix,
} from "./core.js";

type NuxtHookName = "build:before" | "nitro:build:before";

export interface NuxtLike {
	hook?: (name: NuxtHookName, callback: () => Promise<void>) => void;
	options?: {
		runtimeConfig?: Record<string, unknown>;
	};
}

export interface StatixNuxtOptions extends StatixAdapterOptions {
	runOnBuild?: boolean;
	hook?: NuxtHookName;
}

export interface NuxtModuleLike {
	meta: {
		name: string;
		configKey: string;
	};
	defaults: StatixNuxtOptions;
	setup: (options: StatixNuxtOptions, nuxt: NuxtLike) => void | Promise<void>;
}

const DEFAULTS: StatixNuxtOptions = {
	command: "ci",
	enabled: false,
	failOnError: true,
	hook: "build:before",
};

export const createNuxtStatixScripts = (): Record<string, string> =>
	createStatixPackageScripts("nuxt");

export const createNuxtStatixWorkflow = (): string => createStatixCiWorkflow();

export const runNuxtStatix = async (options: StatixNuxtOptions = {}): Promise<StatixRunResult> =>
	maybeRunStatix("nuxt", {
		...options,
		enabled: options.enabled ?? options.runOnBuild ?? false,
	});

export const createStatixNuxtModule = (defaults: StatixNuxtOptions = {}): NuxtModuleLike => ({
	meta: {
		name: "statix/nuxt",
		configKey: "statix",
	},
	defaults: { ...DEFAULTS, ...defaults },
	setup(options, nuxt) {
		const merged = { ...DEFAULTS, ...defaults, ...options };
		nuxt.hook?.(merged.hook ?? "build:before", async () => {
			await runNuxtStatix(merged);
		});
	},
});

export default createStatixNuxtModule();
