import { describe, expect, it, vi } from "vitest";
import type { AppUpdateManifest } from "../types";

vi.mock("../services/ipc", () => ({
  ipcInvoke: vi.fn(),
}));

import {
  compareReleaseVersions,
  resolveAppUpdateInfo,
  resolveUpdateUrl,
} from "../services/appUpdate";

const manifest: AppUpdateManifest = {
  version: "0.2.0",
  releasedAt: "2026-04-23",
  channel: "stable",
  installers: [
    {
      id: "windows-x64",
      label: "Windows x64",
      url: "https://github.com/r1n7aro/Locus/releases/download/v0.2.0/locus_0.2.0_x64-setup.exe",
      platform: "windows",
      arch: "x64",
      includesManagedPython: true,
      includesManagedGit: true,
      requiresSystemPython: false,
      requiresSystemGit: false,
    },
    {
      id: "windows-x64-without-embed-python-git",
      label: "Windows x64 - system Python/Git",
      url: "https://github.com/r1n7aro/Locus/releases/download/v0.2.0/locus_0.2.0_x64-without_embed_python_git-setup.exe",
      platform: "windows",
      arch: "x64",
      includesManagedPython: false,
      includesManagedGit: false,
      requiresSystemPython: true,
      requiresSystemGit: true,
    },
  ],
  locales: {
    zh: {
      title: "发现新版本",
      summary: "Locus 0.2.0 已发布。",
      changelogUrl: "/overview/latest-version",
      changes: [
        {
          title: "新增",
          items: [
            "新增更新弹窗",
          ],
        },
      ],
    },
    en: {
      title: "Update available",
      summary: "Locus 0.2.0 is available.",
      changelogUrl: "/en/overview/latest-version",
      changes: [
        {
          title: "Added",
          items: [
            "Added the update modal",
          ],
        },
      ],
    },
  },
};

describe("compareReleaseVersions", () => {
  it("compares numeric versions in order", () => {
    expect(compareReleaseVersions("0.1.9", "0.2.0")).toBeLessThan(0);
    expect(compareReleaseVersions("0.2.0", "0.2.0")).toBe(0);
    expect(compareReleaseVersions("0.3.0", "0.2.0")).toBeGreaterThan(0);
  });

  it("detects updates across many skipped versions", () => {
    expect(compareReleaseVersions("0.1.0", "2.8.3")).toBeLessThan(0);
    expect(compareReleaseVersions("0.1.0", "12.0.0")).toBeLessThan(0);
  });

  it("treats prerelease as older than the stable release", () => {
    expect(compareReleaseVersions("0.2.0-beta.1", "0.2.0")).toBeLessThan(0);
    expect(compareReleaseVersions("0.2.0", "0.2.0-beta.1")).toBeGreaterThan(0);
  });

  it("ignores build metadata during comparison", () => {
    expect(compareReleaseVersions("1.0.0", "1.0.0+build.7")).toBe(0);
    expect(compareReleaseVersions("1.0.0+build.2", "1.0.0+build.10")).toBe(0);
  });

  it("keeps hyphenated prerelease identifiers ordered", () => {
    expect(compareReleaseVersions("1.0.0-rc-1", "1.0.0-rc-2")).toBeLessThan(0);
    expect(compareReleaseVersions("1.0.0-rc-2", "1.0.0-rc-1")).toBeGreaterThan(0);
  });
});

describe("resolveAppUpdateInfo", () => {
  it("returns localized update info when the remote version is newer", () => {
    const info = resolveAppUpdateInfo(manifest, "0.1.0", "zh");

    expect(info).toEqual(
      expect.objectContaining({
        currentVersion: "0.1.0",
        latestVersion: "0.2.0",
        title: "发现新版本",
        changelogUrl: "https://unity.farlocus.com/overview/latest-version",
        releaseUrl: "https://github.com/r1n7aro/Locus/releases/tag/v0.2.0",
        downloadUrl: "https://github.com/r1n7aro/Locus/releases/download/v0.2.0/locus_0.2.0_x64-setup.exe",
        downloadLabel: "Windows x64",
        sourceKind: "remote",
        sourceBaseUrl: "https://unity.farlocus.com",
      }),
    );
  });

  it("keeps the installer flavor that bundles the remote app", () => {
    const withRemoteApp = {
      ...manifest,
      installers: [
        ...manifest.installers!,
        {
          id: "windows-x64-with-remote-app",
          label: "Windows x64 - with Locus Remote",
          url: "https://github.com/r1n7aro/Locus/releases/download/v0.2.0/locus_0.2.0_x64-with_remote_app-setup.exe",
          platform: "windows",
          arch: "x64",
          includesManagedPython: true,
          includesManagedGit: true,
          requiresSystemPython: false,
          requiresSystemGit: false,
          includesRemoteApp: true,
        },
      ],
    };

    const plain = resolveAppUpdateInfo(withRemoteApp, "0.1.0", "zh");
    expect(plain?.downloadLabel).toBe("Windows x64");
    const bundled = resolveAppUpdateInfo(withRemoteApp, "0.1.0", "zh", undefined, "remote", "stable", { remoteApp: true });
    expect(bundled?.downloadUrl).toContain("with_remote_app");
    // Older manifests without the flavor fall back to the default installer.
    const legacy = resolveAppUpdateInfo(manifest, "0.1.0", "zh", undefined, "remote", "stable", { remoteApp: true });
    expect(legacy?.downloadLabel).toBe("Windows x64");
  });

  it("offers a macOS update only for a compatible native architecture", () => {
    const forMac = (target: AppUpdateManifest, arch: string) => resolveAppUpdateInfo(
      target, "0.1.0", "en", undefined, "remote", "stable", { platform: "macos", arch },
    );
    expect(forMac(manifest, "aarch64")).toBeNull();
    const macInstaller = {
      ...manifest.installers![1],
      id: "macos-arm64",
      label: "Apple silicon",
      url: "https://github.com/r1n7aro/Locus/releases/download/v0.2.0-mac/Locus.dmg",
      platform: "macos",
      arch: "arm64",
    };
    const mixed = { ...manifest, installers: [...manifest.installers!, macInstaller] };
    expect(forMac(mixed, "x86_64")).toBeNull();
    expect(forMac(mixed, "aarch64")?.downloadUrl).toBe(macInstaller.url);
    expect(forMac(mixed, "aarch64")?.releaseUrl).toContain("/releases/tag/v0.2.0-mac");
    expect(resolveAppUpdateInfo(mixed, "0.1.0", "en")?.installer?.id).toBe("windows-x64");
    macInstaller.arch = "x64";
    expect(forMac(mixed, "x86_64")?.downloadUrl).toBe(macInstaller.url);
    macInstaller.arch = "universal";
    expect(forMac(mixed, "aarch64")?.downloadUrl).toBe(macInstaller.url);
  });

  it("returns the requested locale when it exists", () => {
    const info = resolveAppUpdateInfo(manifest, "0.1.0", "en");

    expect(info?.title).toBe("Update available");
    expect(info?.changes[0]?.title).toBe("Added");
  });

  it("carries explicit release channels for current and latest versions", () => {
    const info = resolveAppUpdateInfo(
      {
        ...manifest,
        channel: "experimental",
      },
      "0.1.0",
      "zh",
      undefined,
      "remote",
      "experimental",
    );

    expect(info?.currentChannel).toBe("experimental");
    expect(info?.latestChannel).toBe("experimental");
    expect(info?.currentIsExperimental).toBe(true);
    expect(info?.latestIsExperimental).toBe(true);
  });

  it("resolves the browser update target to the GitHub release page", () => {
    const info = resolveAppUpdateInfo({
      ...manifest,
      installers: [],
      locales: {
        zh: {
          ...manifest.locales.zh,
          downloadChannels: [
            {
              label: "Windows x64",
              url: "https://github.com/r1n7aro/Locus/releases/download/v0.2.0/locus_0.2.0_x64-setup.exe",
            },
          ],
        },
      },
    }, "0.1.0", "zh");

    expect(info?.releaseUrl).toBe("https://github.com/r1n7aro/Locus/releases/tag/v0.2.0");
    expect(info?.downloadUrl).toBe("https://unity.farlocus.com/overview/latest-version");
  });

  it("skips the dialog when the local build is already current", () => {
    expect(resolveAppUpdateInfo(manifest, "0.2.0", "zh")).toBeNull();
    expect(resolveAppUpdateInfo(manifest, "0.3.0", "zh")).toBeNull();
  });

  it("treats build metadata as the same released version", () => {
    expect(resolveAppUpdateInfo(manifest, "0.2.0+build.9", "zh")).toBeNull();
  });
});

describe("resolveUpdateUrl", () => {
  it("resolves relative docs paths against the public docs host", () => {
    expect(resolveUpdateUrl("/overview/latest-version")).toBe(
      "https://unity.farlocus.com/overview/latest-version",
    );
    expect(resolveUpdateUrl("https://unity.farlocus.com/en/overview/latest-version")).toBe(
      "https://unity.farlocus.com/en/overview/latest-version",
    );
    expect(resolveUpdateUrl("/overview/latest-version", "http://localhost:3002")).toBe(
      "http://localhost:3002/overview/latest-version",
    );
  });
});
