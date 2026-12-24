# Contract samples

These files hold what other programs, other releases and stored data expect of this service.
All data is synthetic.

The tests read them through `sirius_testkit::contracts`. A message or a document of one crate is
tested in that crate, for example in `crates/sirius-internal/tests/contracts.rs`; the configuration
keys in `src/config/tests/contracts/`, and what a whole service answers in
`src/assembly/tests/contracts/`.

| Files | What they pin |
| --- | --- |
| `peer/requests.jsonl`, `peer/replies.jsonl` | Node to node: every operation, a success and every failure, one message per line |
| `peer/update-hints.jsonl` | The hint that announces a Master publication |
| `errors.jsonl` | Every error: HTTP answer, failure sent to a peer, whether it counts against a node |
| `published-manifests.jsonl` | Master manifests, with and without `resource_version` and `releaseVersion` |
| `resource-snapshots.jsonl` | Resource snapshots of schema 2 (JP) and 3 (HK/EN/KR) with `client_version` |
| `asset-updater/` | The job calls to `sirius-asset-updater`, its answers, and the dispatch ledger on disk |
| `master-store/` | Three installed snapshots; the oldest has the 1.1 format |
| `master-routes.json`, `master-routes-postgres.json` | The Master routes of the API and of the registry over that store, on files and on PostgreSQL |
| `master-notifications.json` | The request that a consumer receives after a publication |
| `status-*.json` | Status documents, `/health`, `/regions`, `/protocol` and `/system` |
| `config/api.yaml`, `config/registry.yaml` | Every configuration key of the two services |
| `config/defaults.json` | What each key means when it is left out; `<required>` if it cannot be |
| `vectors.json` | Stored identities, computed by `vectors.py` without the code of the service |

Values that differ from one run to the next are replaced: `<time>`, `<snapshot>`, `<commit>`,
`<sequence n>`, `<migration>`.

## When a test fails

A sample shows what is already deployed or stored, so a failure asks for a decision and not for
a new sample.

- **Peer messages and update hints.** Both sides reject unknown fields, so an added field already
  breaks a node of the previous release. Raise `contract_version`, or write down the order in
  which the nodes are upgraded, and keep the old samples next to the new ones.
- **Manifests, resource snapshots and job requests.** Registry consumers and
  `sirius-asset-updater` read them, and the updater rejects unknown fields as well. Release the
  reader first and name the order in the changelog.
- **Vectors, the store and the ledger.** Stored data carries these identities. A new value makes
  the service resend jobs, publish a Master again or log in again, so it needs a migration.
- **Error table, status documents and defaults.** Operators and clients depend on them. Change
  the sample in the same commit as the code and name the change in the changelog.
- **Configuration.** A new key belongs into the YAML file, a removed one breaks existing files.

Consumers rely on the differences between the API and the registry that the `master-routes` files
show. A row may only change on purpose.

The feature `preserve_order` of `serde_json` must stay off. It would change the order of the keys
in peer replies, status documents and entity tags.

## Vectors

`vectors.py` needs Python 3 and nothing else. It restates every identity from its definition;
`proto_descriptors.py` compiles the protocol definitions for the bundle fingerprints. The step
`tooling` of `scripts/test-gate.sh`, which CI runs, makes the comparison.

```sh
python3 -B tests/fixtures/contracts/vectors.py          # compares with vectors.json
python3 -B tests/fixtures/contracts/vectors.py --write  # writes vectors.json
```

The fingerprints of the default protocol bundles change with the files in `protocol/`. The other
vectors change only when a definition changes.
