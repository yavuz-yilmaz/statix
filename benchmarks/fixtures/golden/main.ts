import { getOptions } from "./internal";

export function loadOptions(payload: unknown, a = 1, b = 2, c = 3, d = 4, e = 5, f = 6) {
    const options = payload as any;
    return getOptions(options, a + b + c + d + e + f);
}
