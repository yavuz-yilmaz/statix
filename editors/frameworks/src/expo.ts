import {
	type StatixAdapterOptions,
	type StatixRunResult,
	createStatixCiWorkflow,
	createStatixPackageScripts,
	maybeRunStatix,
} from "./core.js";

export interface ExpoConfigLike {
	extra?: Record<string, unknown>;
	[name: string]: unknown;
}

export interface StatixExpoOptions extends StatixAdapterOptions {
	/**
	 * Expo config plugins run while resolving app config. Keep scan execution out
	 * of that path unless a host integration explicitly opts in.
	 */
	runDuringConfig?: boolean;
}

export const createExpoStatixScripts = (): Record<string, string> =>
	createStatixPackageScripts("expo");

export const createExpoStatixWorkflow = (): string => createStatixCiWorkflow();

export const runExpoStatix = async (options: StatixExpoOptions = {}): Promise<StatixRunResult> =>
	maybeRunStatix("expo", {
		...options,
		enabled: options.enabled ?? options.runDuringConfig ?? false,
	});

const withStatixExpo = <TConfig extends ExpoConfigLike>(
	config: TConfig,
	_options: StatixExpoOptions = {},
): TConfig => {
	const extra = {
		...config.extra,
		statix: {
			command: "statix ci",
			hook: "statix hook install",
			enabled: true,
		},
	};

	return { ...config, extra };
};

export default withStatixExpo;
