import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";

// README 是整页文档，没有逐句回退：哪份漏改了，读者就看到一份半新半旧的页面。
// 这里拦住最容易漏的改动：章节结构和语言切换链接。
//
// Fork 说明：上游 v4 维护 8 份 README 并带赞助商表；本 fork 刻意只保留 3 份
// 自我描述为 "CC Switch Fork" 的 README（无赞助商表、无 HTML 链接），所以
// 不做与上游英文版的结构对齐，只要求 3 份 fork README 相互不落后。
const ROOT = path.resolve(__dirname, "../..");

const READMES = [
  ["README.md", "English"],
  ["README_ZH.md", "中文"],
  ["README_JA.md", "日本語"],
] as const;

const read = (file: string) => readFileSync(path.join(ROOT, file), "utf8");

const headingLevels = (text: string) =>
  [...text.matchAll(/^(#{1,4}) /gm)].map((m) => m[1].length);

const english = read("README.md");

// 每份 README 开头的 fork 自我描述（语言本地化后的同一句话）。
const FORK_TAGLINES: Record<(typeof READMES)[number][0], string> = {
  "README.md":
    "This fork keeps the Web runtime as the only official GitHub Release deliverable.",
  "README_ZH.md": "当前仓库的 GitHub Releases 仅正式发布 Web 运行版本。",
  "README_JA.md":
    "このリポジトリの GitHub Releases は Web 実行版のみを正式公開します。",
};

describe.each(READMES)("%s", (file) => {
  it("exists", () => {
    expect(existsSync(path.join(ROOT, file))).toBe(true);
  });

  const text = existsSync(path.join(ROOT, file)) ? read(file) : "";

  it("identifies itself as the fork README", () => {
    expect(text).toContain("# CC Switch Fork");
    expect(text).toContain(FORK_TAGLINES[file]);
  });

  it("links every other fork README from its language switcher", () => {
    const switcher = text
      .split("\n")
      .find((line) => line.includes("README_") || line.includes("English |"));
    expect(switcher, "language switcher line").toBeDefined();
    for (const [other, name] of READMES) {
      if (other === file) {
        // 自身语言不带链接（fork 的切换行写法：`English | [中文](README_ZH.md) | ...`）。
        expect(switcher).toContain(name);
        expect(switcher).not.toContain(`[${name}](${other})`);
      } else {
        expect(switcher).toContain(`[${name}](${other})`);
      }
    }
  });

  it("keeps the same heading structure as the English fork README", () => {
    expect(headingLevels(text)).toEqual(headingLevels(english));
  });
});
