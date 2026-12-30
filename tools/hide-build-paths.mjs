// Release programs must not hold the folder names of the PC that built them: the home folder names its user.
import { homedir } from 'node:os';

const windows = process.platform === 'win32';

/** `env` with the compiler told to write `C:\build` (`/build`) for the home folder. */
export function hideBuildPaths(env) {
  // This variable replaces the flags in .cargo/config.toml, so the one for Windows is repeated.
  const flags = windows ? ['-C', 'link-arg=/IGNORE:4099'] : [];
  if (env.RUSTFLAGS) flags.push(...env.RUSTFLAGS.split(' ').filter(Boolean));
  if (env.CARGO_ENCODED_RUSTFLAGS) flags.push(...env.CARGO_ENCODED_RUSTFLAGS.split('\x1f'));
  flags.push(`--remap-path-prefix=${homedir()}=${windows ? 'C:\\build' : '/build'}`);
  // Windows calls it `Path`; a copy of the environment no longer finds that under PATH.
  const { [Object.keys(env).find((name) => name.toUpperCase() === 'PATH')]: PATH, ...rest } = env;
  return { ...rest, PATH, CARGO_ENCODED_RUSTFLAGS: flags.join('\x1f') };
}
