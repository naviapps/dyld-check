# dyld-check

Follow the public contract in [README.md](README.md) and in the doc comments of
[src/lib.rs](src/lib.rs).

Only read the checked files. Never run, load, sign or change them, and stay independent of Xcode. Only
the tests run images, and only those that they build.

Follow what dyld does, not what a bundle should look like. Confirm a new rule in
[dyld's source](https://github.com/apple-oss-distributions/dyld), if it has the rule, and with small
executables on macOS before you encode it. Vary the SDK, the signature and the architecture, since many
rules depend on them. A problem that is reported for working software is a bug in this crate, so compare
the result with installed apps after changing a rule.

Report a problem for what can fail on another Mac. Keep policies of one product, such as required
libraries or licenses, with that product.

Use `mise run check`. Build test images in memory where possible, so that tests also run on Linux.
Write maintained code, comments and documentation in English.
