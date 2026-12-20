# jp-reiki-builder

Builds Japanese prefectural law repositories as git history, one commit per amending law,
generated from each prefecture's official D1-Law OpenSearch database.

Modeled after and respectfully following [Kohei-Wada/houritsu-builder](https://github.com/Kohei-Wada/houritsu-builder)
and [Kohei-Wada/houritsu](https://github.com/Kohei-Wada/houritsu) by Kohei Wada.

Design and operational criteria: [`docs/design.md`](docs/design.md).

## Quick start

```sh
cargo build --release --locked

# List configured prefectures (add --active-only or --json for CI)
./target/release/jp-reiki-builder list-jurisdictions

# Fetch incrementally into ~/.cache/jp-reiki/nagano (--full refetches everything)
./target/release/jp-reiki-builder fetch --jurisdiction nagano

# Build the data repository offline and deterministically
./target/release/jp-reiki-builder build --jurisdiction nagano --out ../nagano-reiki
```

You can also pass `-j <slug>` or set `REIKI_JURISDICTION=<slug>`, and override the built-in
`config/jurisdictions.json` with `--config <path>`.

## Reproducing and verifying

Every generated data repository (such as [`noiehoie/nagano-reiki`](https://github.com/noiehoie/nagano-reiki))
is reproducible from its prefecture's official law database using this builder alone, with no
API key and no private server.

### Reproducing a repository locally

```sh
cargo build --release --locked
./target/release/jp-reiki-builder fetch --jurisdiction nagano
./target/release/jp-reiki-builder build --jurisdiction nagano --out ./nagano-reiki-local
```

Default cache path: `~/.cache/jp-reiki/<slug>` (respecting `$XDG_CACHE_HOME` when set).
Cache archives can be packed and restored with `zstd --long=31`:

```sh
./target/release/jp-reiki-builder pack --jurisdiction nagano | zstd -3 --long=31 -T0 > nagano-cache.tar.zst
zstd -d --long=31 -c nagano-cache.tar.zst | ./target/release/jp-reiki-builder unpack --jurisdiction nagano
```

### Verifying a law file against the live server

`verify` checks that a file in a generated repository checkout matches what the prefecture's
official D1-Law server serves now. It refetches the law named in the file's YAML frontmatter
(`law_id`, `revision_id`), renders it with the build's code, runs the fidelity and clean-room
gates, and compares bytes. No API key is needed, and nothing is written to the cache or checkout.

```sh
cd nagano-reiki
jp-reiki-builder verify --jurisdiction nagano laws/ordinance/<shard>/<law-id>.md
jp-reiki-builder verify --jurisdiction nagano <law-id>                      # looked up in --repo (default .)
jp-reiki-builder verify --jurisdiction nagano <law-id> --repo ./nagano-reiki
jp-reiki-builder verify --jurisdiction nagano <law-id> --revision <revision-id>
```

`--revision` checks that revision from the history of `HEAD` instead of the working file
(note: prefectural D1-Law OpenSearch servers serve only current enforced revisions and
promulgated future `upcoming` revisions; superseded past revisions cannot be refetched and
exit `2` with an explicit explanation).

Exit codes:

- `0`: `OK <file>` — byte-for-byte match with the live server.
- `1`: `MISMATCH <file>: <reason>` followed by a short diff. The reason is one of:
  - `local content differs`: the file is not as committed in the checkout.
  - `D1-Law updated since the build`: the server serves a newer revision than the checkout.
  - `the commit differs from D1-Law`: either the commit was changed, or the server updated text in place.
- `2`: operational or lookup error (e.g. network error, missing file, or superseded past revision).

## Acknowledgements

This project is modeled directly after [Kohei-Wada/houritsu](https://github.com/Kohei-Wada/houritsu)
and [Kohei-Wada/houritsu-builder](https://github.com/Kohei-Wada/houritsu-builder) by Kohei Wada.
It preserves `houritsu`'s 6-item data repository layout, 11-key YAML frontmatter, verbatim
statute rendering, mandatory fidelity/lint/clean-room build gates, and public GitHub Actions
reproducibility.

## License

MIT. See [`LICENSE`](LICENSE). For the generated data repositories (statute text under
Copyright Act of Japan Article 13 and CC BY 4.0 for original packaging), see the `LICENSE`
file inside each data repository.
