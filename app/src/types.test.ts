import { describe, expect, it } from "vitest";
import { compactTokens, pluginTitle, totalInput, type Plugin } from "./types";

describe("compactTokens", () => {
  it("keeps small counts exact", () => {
    expect(compactTokens(0)).toBe("0");
    expect(compactTokens(999)).toBe("999");
  });
  it("shows thousands compactly", () => {
    expect(compactTokens(1000)).toBe("1.0k");
    expect(compactTokens(8412)).toBe("8.4k");
    expect(compactTokens(18_400)).toBe("18k");
  });
  it("doesn't print 10.0k or 1000k at the edges", () => {
    expect(compactTokens(9_960)).toBe("10k");
    expect(compactTokens(999_800)).toBe("1M");
    expect(compactTokens(1_250_000)).toBe("1.3M");
    expect(compactTokens(12_000_000)).toBe("12M");
  });
  it("never renders NaN", () => {
    expect(compactTokens(NaN)).toBe("—");
    expect(compactTokens(undefined as unknown as number)).toBe("—");
    expect(compactTokens(-5)).toBe("0");
  });
});

describe("totalInput", () => {
  it("counts cached tokens as input", () => {
    expect(totalInput({ input_tokens: 1, output_tokens: 100, cache_creation_input_tokens: 2, cache_read_input_tokens: 3 })).toBe(6);
  });
});

describe("pluginTitle", () => {
  const plugin = (key: string, manifest: Partial<NonNullable<Plugin["manifest"]>> | null) =>
    ({ key, manifest }) as unknown as Plugin;
  it("prefers the manifest's title, then its name, then the key", () => {
    expect(pluginTitle(plugin("p:x", { title: "Linear", name: "linear" }))).toBe("Linear");
    expect(pluginTitle(plugin("p:x", { title: null, name: "linear" }))).toBe("linear");
    expect(pluginTitle(plugin("project:mine", null))).toBe("mine");
    expect(pluginTitle(plugin("bare", null))).toBe("bare");
  });
});
