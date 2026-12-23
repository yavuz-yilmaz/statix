import {
	type StatixAdapterOptions,
	type StatixRunResult,
	createStatixCiWorkflow,
	createStatixPackageScripts,
	maybeRunStatix,
} from "./core.js";

export interface AstroIntegration {
	name: string;
	hooks: {
		"astro:build:start"?: () => Promise<void>;
	};
}

export interface StatixAstroOptions extends StatixAdapterOptions {
	runOnBuild?: boolean;
}

export const createAstroStatixScripts = (): Record<string, string> =>
	createStatixPackageScripts("astro");

export const createAstroStatixWorkflow = (): string => createStatixCiWorkflow();

export const runAstroStatix = async (options: StatixAstroOptions = {}): Promise<StatixRunResult> =>
	maybeRunStatix("astro", {
		...options,
		enabled: options.enabled ?? options.runOnBuild ?? false,
	});

const statixAstro = (options: StatixAstroOptions = {}): AstroIntegration => ({
	name: "statix/astro",
	hooks: {
		"astro:build:start": async () => {
			await runAstroStatix(options);
		},
	},
});

export default statixAstro;
