# goldenfork

Find the interesting forks of a GitHub repo.

It crawls the fork network and shows stars, child forks, fork date, last push,
and how far each fork is ahead/behind upstream — ranked by an interest score
instead of raw star count.

![goldenfork HTML report](docs/report.png)

## Install

```sh
cargo install --path .
```

Needs a GitHub token from `GITHUB_TOKEN`, `GH_TOKEN`, or `gh auth token`.

## Use

```sh
goldenfork sharkdp/fd                    # terminal table
goldenfork sharkdp/fd --out report.html  # sortable, self-contained page
goldenfork sharkdp/fd --tui              # terminal UI
goldenfork --serve                       # live page on 127.0.0.1:8787
```

Targets can be `owner/repo`, `owner repo`, `https://github.com/owner/repo`,
`git@github.com:owner/repo.git`, or a bare name resolved against your `gh` login.

![goldenfork TUI](docs/tui.png)

## How it works

Ahead/behind costs one GitHub compare call per fork; everything else comes free
with the paginated fork listing. `--budget 300` picks the 300 most interesting
forks for that call, so re-runs skip anything already measured. `--budget all`
measures every fork, `--budget 0` none.

Without a token, GitHub's 60 requests/hour keeps runs at depth 1 with no compare
calls. With one, the defaults are depth 2 and a budget of 300.

Results are cached in `$XDG_CACHE_HOME/goldenfork` with ETags, keyed to each
fork's last push. That makes reruns nearly free and lets you work offline:

```sh
goldenfork --list-cache
goldenfork --cached sharkdp/fd --out report.html
```

In the TUI: `s` sort, `r` reverse, `/` filter, `Enter` open the fork,
`O` open the compare view, `q` quit.

Full flag list: `goldenfork --help`.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
