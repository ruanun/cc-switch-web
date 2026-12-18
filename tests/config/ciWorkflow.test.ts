import { readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import picomatch from "picomatch";
import { describe, expect, it } from "vitest";
import { parse } from "yaml";

interface Step {
  id?: string;
  name: string;
  run?: string;
  with?: Record<string, string>;
}

const root = path.resolve(__dirname, "../..");
const workflow = parse(
  readFileSync(path.join(root, ".github/workflows/ci.yml"), "utf8"),
) as {
  jobs: {
    changes: { outputs: Record<string, string>; steps: Step[] };
    backend: {
      "runs-on": string;
      if: string;
      steps: Step[];
      strategy?: unknown;
    };
    "web-runtime": { if: string };
    "frontend-contracts": { if: string; steps: Step[] };
    "ci-gate": { needs: string[] };
  };
};
const filterStep = workflow.jobs.changes.steps.find((s) => s.id === "filter")!;
const filters = parse(filterStep.with!.filters) as Record<string, string[]>;
const backend = workflow.jobs.backend;
const backendStep = (name: string) =>
  backend.steps.find((s) => s.name === name)!;

// fork 只发布 Web：CI 后端检查固定在 headless 面，桌面 cfg 代码保留但不编译。
// 这些断言防止 ci.yml 回退到上游的三平台桌面矩阵或悄悄丢掉 headless 固定。
describe("CI backend wiring", () => {
  it("gates the backend job directly on the backend path filter", () => {
    expect(workflow.jobs.changes.outputs.backend).toBe(
      "${{ steps.filter.outputs.backend }}",
    );
    expect(backend.if).toBe("needs.changes.outputs.backend == 'true'");
  });

  it("runs a single Linux job pinned to the headless surface", () => {
    expect(backend["runs-on"]).toBe("ubuntu-22.04");
    expect(backend.strategy).toBeUndefined();

    expect(backendStep("Check Rust formatting").run).toContain(
      "cargo fmt --check",
    );

    const clippy = backendStep("Clippy").run!;
    expect(clippy).toContain(
      "--no-default-features --features headless,test-hooks",
    );
    expect(clippy).toContain("-D warnings");
    expect(clippy).toContain("--all-targets");

    const tests = backendStep("Run tests").run!;
    expect(tests).toContain("cargo nextest run");
    expect(tests).toContain(
      "--no-default-features --features headless,test-hooks",
    );
    expect(tests).toContain("--profile ci");

    // Windows headless 面守门：交叉检查步骤必须存在且钉住同一 feature 面。
    const winCheck = backendStep("Check Windows headless (cross-compile)").run!;
    expect(winCheck).toContain("--target x86_64-pc-windows-gnu");
    expect(winCheck).toContain(
      "--no-default-features --features headless,test-hooks",
    );
    expect(winCheck).toContain("--all-targets");
  });

  it("keeps desktop and WSL platform machinery out of CI", () => {
    const names = backend.steps.map((s) => s.name).join("\n");
    expect(names).not.toContain("macOS");
    expect(names).not.toContain("WSL2");
    expect(names).not.toContain("Defender");
    const all = JSON.stringify(workflow.jobs);
    expect(all).not.toContain("windows-2025");
    expect(all).not.toContain("macos-15");
    for (const area of [
      "wsl",
      "macos_full",
      "macos_clippy",
      "macos_integration",
    ]) {
      expect(workflow.jobs.changes.outputs[area]).toBeUndefined();
    }
    expect(filters.wsl).toBeUndefined();
    expect(filters.macos_full).toBeUndefined();
    expect(filters.macos_integration).toBeUndefined();
  });

  it("gates web-runtime on web or backend changes and aggregates the gate", () => {
    expect(workflow.jobs["web-runtime"].if).toBe(
      "needs.changes.outputs.web == 'true' || needs.changes.outputs.backend == 'true'",
    );
    const gate = workflow.jobs["ci-gate"];
    for (const job of [
      "backend",
      "web-runtime",
      "frontend",
      "frontend-tests",
    ]) {
      expect(gate.needs).toContain(job);
    }
  });
});

function rustFiles(dir: string): string[] {
  return readdirSync(path.join(root, dir), { withFileTypes: true }).flatMap(
    (entry) => {
      const file = `${dir}/${entry.name}`;
      return entry.isDirectory()
        ? rustFiles(file)
        : file.endsWith(".rs")
          ? [file]
          : [];
    },
  );
}

describe("CI platform path coverage", () => {
  const sources = [
    ...rustFiles("src-tauri/src"),
    ...rustFiles("src-tauri/tests"),
  ].map((file) => ({
    file,
    source: readFileSync(path.join(root, file), "utf8"),
  }));

  it("runs the coverage check for Rust-only PRs, including new modules", () => {
    const matches = picomatch(filters.frontend_contracts, { dot: true });
    expect(matches("src-tauri/src/new_platform_module.rs")).toBe(true);
    expect(sources.filter(({ file }) => !matches(file))).toEqual([]);
    const job = workflow.jobs["frontend-contracts"];
    expect(job.if).toBe(
      "needs.changes.outputs.frontend_contracts == 'true' && needs.changes.outputs.frontend != 'true'",
    );
    expect(
      job.steps.some((step) =>
        step.run?.includes("tests/config/ciWorkflow.test.ts"),
      ),
    ).toBe(true);
  });
});
