import { execFileSync } from "node:child_process";

// The NuGet package includes ILRepack.runtimeconfig.json. Use the same
// .NET host as the managed builds on systems that can't launch a PE directly.
export function runIlRepack(exe, args, cwd) {
  const options = { cwd, stdio: "inherit" };
  if (process.platform === "win32") {
    execFileSync(exe, args, options);
  } else {
    execFileSync("dotnet", [exe, ...args], options);
  }
}
