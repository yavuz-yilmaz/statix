import {
	type SlopdetectorAdapterOptions,
	type SlopdetectorRunResult,
	createSlopdetectorCiWorkflow,
	createSlopdetectorPackageScripts,
	maybeRunSlopdetector,
} from "./core.js";

export interface AstroIntegration {
	name: string;
	hooks: {
		"astro:build:start"?: () => Promise<void>;
	};
}

export interface SlopdetectorAstroOptions extends SlopdetectorAdapterOptions {
	runOnBuild?: boolean;
}

export const createAstroSlopdetectorScripts = (): Record<string, string> =>
	createSlopdetectorPackageScripts("astro");

export const createAstroSlopdetectorWorkflow = (): string => createSlopdetectorCiWorkflow();

export const runAstroSlopdetector = async (options: SlopdetectorAstroOptions = {}): Promise<SlopdetectorRunResult> =>
	maybeRunSlopdetector("astro", {
		...options,
		enabled: options.enabled ?? options.runOnBuild ?? false,
	});

const slopdetectorAstro = (options: SlopdetectorAstroOptions = {}): AstroIntegration => ({
	name: "slopdetector/astro",
	hooks: {
		"astro:build:start": async () => {
			await runAstroSlopdetector(options);
		},
	},
});

export default slopdetectorAstro;
