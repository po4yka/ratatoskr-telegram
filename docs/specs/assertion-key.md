# Assertion key

How an operator creates the Ed25519 seed that signs Platform identity assertions, and derives the
public key that Edge is configured with. The seed is never printed.

- `ratatoskr-telegram-webhook assertion-key generate <path>` creates `<path>` with mode 0600, writes a
  new seed as 64 lowercase hexadecimal characters and one newline, and prints the public key on one
  line. It refuses a path that exists and leaves that file unchanged.
- `ratatoskr-telegram-webhook assertion-key public <path>` reads a seed file in the format that the
  services read, and prints the same public key and nothing else on stdout.
- The public key is base64 in the standard alphabet, with padding.
- Neither command prints the seed on any stream. A short, empty or non-hexadecimal seed is refused
  without an echo of its text.
- A wrong first argument or an unknown `assertion-key` action exits 64 and does not start the service.
  Any other failure exits 1.
- The derivation follows RFC 8032. The seed
  `9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60` gives
  `11qYAYKxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo=`.

Tests: `services/webhook/tests/assertion_key.rs`, `crates/platform-api/tests/assertion_key.rs`.
