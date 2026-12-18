# Security policy

audiohash reads files from anywhere, and people trust its hashes to tell them whether two files are the same. Anything that breaks either of those is a security bug.

## What counts

- **Two files that play differently but hash the same.** In stream mode that's any change a player would actually play, apart from the tags the README says don't count. In PCM mode it's two files with different samples.
- **A file that crashes or hangs it, or eats memory.** A crash or panic, a hang, or memory use way out of line with the file's size.
- **The command line being tricked.** File names that forge lines in its output, a folder walk that never ends, or anything that makes `--check` pass when it shouldn't.

Things that don't count, because they're how it's meant to work:

- Tags changing playback without changing the hash. ReplayGain, R128, `iTunSMPB` and FLAC's channel mask comment are all left out on purpose, and the README says so.
- A file coming back as `Malformed` or `Unsupported`. Refusing a file players read two ways is the point, not a bug. If it's a normal file from a common tool, though, I'd still like to hear about it as an ordinary issue.
- Lossy audio in PCM mode, and the formats the README lists as not supported yet.

## Reporting

Please report privately through GitHub: open the **Security** tab on this repo and click **Report a vulnerability**. Don't open a public issue for it.

Tell me what you found, which version or commit you tested, and how to see it happen. A sample file that shows it, or a script that builds one, is the most useful thing you can send. For a hash collision, send both files and both hashes.

## AI-found bugs

Reports from AI tools are welcome, as long as they've been validated and explained:

- **Validated** means you've run it against audiohash yourself and seen it happen, ideally with a file I can run too. A model saying something might be possible isn't a report.
- **Explained** means you say in your own words what's going wrong and why it matters, and which player or decoder disagrees with audiohash if it's a hash bypass.

I'll close reports that are just pasted tool output nobody's checked. It's not about where the bug came from, it's that I can't spend my time proving someone else's guess.

## What happens next

It's just me, so I can't promise a time, but I'll reply as soon as I can. Once I've confirmed it, I'll fix it, release the fix, and credit you in the changelog if you'd like.

If a fix changes what any existing file hashes to, the `ah1` prefix moves on and the changelog says so, the same as any other change to the hash format. Most fixes don't, because a file players read two ways gets refused rather than hashed differently.

Only the latest release gets fixes.
