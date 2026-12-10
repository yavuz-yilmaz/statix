import {
	type SlopdetectorAdapterOptions,
	type SlopdetectorRunResult,
	createSlopdetectorCiWorkflow,
	createSlopdetectorPackageScripts,
	maybeRunSlopdetector,
} from "./core.js";

export interface ExpoConfigLike {
	extra?: Record<string, unknown>;
	[name: string]: unknown;
}

export interface SlopdetectorExpoOptions extends SlopdetectorAdapterOptions {
	/**
	 * Expo config plugins run while resolving app config. Keep scan execution out
	 * of that path unless a host integration explicitly opts in.
	 */
	runDuringConfig?: boolean;
}

export const createExpoSlopdetectorScripts = (): Record<string, string> =>
	createSlopdetectorPackageScripts("expo");

export const createExpoSlopdetectorWorkflow = (): string => createSlopdetectorCiWorkflow();

export const runExpoSlopdetector = async (options: SlopdetectorExpoOptions = {}): Promise<SlopdetectorRunResult> =>
	maybeRunSlopdetector("expo", {
		...options,
		enabled: options.enabled ?? options.runDuringConfig ?? false,
	});

const withSlopdetectorExpo = <TConfig extends ExpoConfigLike>(
	config: TConfig,
	_options: SlopdetectorExpoOptions = {},
): TConfig => {
	const extra = {
		...config.extra,
		slopdetector: {
			command: "slopdetector ci",
			hook: "slopdetector hook install",
			enabled: true,
		},
	};

	return { ...config, extra };
};

export default withSlopdetectorExpo;
