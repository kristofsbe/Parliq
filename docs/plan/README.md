# Parliq: the plan

The spec Parliq is built from. The Markdown is the source of truth; when code and spec disagree, one of them is fixed in the same change.

| Folder | Contents |
|---|---|
| [`docs/`](docs/) | the spec, 00–15, starting with [`00-overview.md`](docs/00-overview.md); [`14-milestones.md`](docs/14-milestones.md) is the build order and [`15-decisions.md`](docs/15-decisions.md) the ADRs |
| [`_brief/`](_brief/) | the planning brief, the draft architecture and the round-2 revision brief |
| [`_research/`](_research/) | phase-A research: the Hex and Inlay source study, models and Labs, product and cleanup |
| [`_reviews/`](_reviews/) | cross-reviews and their resolutions, the measured UI spike, the sign-offs |
| [`tools/`](tools/) | an optional HTML builder for offline reading, with diagram fragments |
| [`site/assets/`](site/assets/) | fonts (OFL), CSS and JS for the HTML build |

The working agreement for coding agents is [`AGENTS.md`](../../AGENTS.md) at the repo root.

To read the spec as a styled offline site with diagrams, build it (the HTML isn't committed):
```sh
python3 -m venv /tmp/pq-venv && /tmp/pq-venv/bin/pip install markdown
/tmp/pq-venv/bin/python docs/plan/tools/build_html.py   # then open docs/plan/site/index.html
```
