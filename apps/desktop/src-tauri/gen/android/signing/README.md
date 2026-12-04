# Android signing: key rotation lineage

`freedrop.lineage` goes here. It is made once by the owner with `apksigner rotate`
(docs/RELEASING.md, 1.4) and holds two certificates (the old debug key, then the release key) and
the old key's signature over the new one. No private key: it is safe to commit, and the release
workflow needs it (`.github/scripts/android-signing.sh`).
