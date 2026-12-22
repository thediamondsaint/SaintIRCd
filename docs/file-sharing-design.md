# File sharing after core IRC compatibility

**Proposal only.** SaintIRCd currently has no upload API, storage, file-transfer negotiation, or attachment UI. Get reliable chat across Harbor and a second independent client before choosing a transfer feature.

| Approach | SaintIRCd's role | Tradeoffs |
| --- | --- | --- |
| Paste a link | Deliver normal `PRIVMSG` text; never fetch the link | Works with the existing wire format and needs no server storage. Link privacy and availability depend on the host chosen by the sender. |
| Client-to-client DCC | For a future compatibility experiment, relay the signaling as ordinary IRC traffic. The clients would decide whether to offer or accept transfers. | Requires support on both ends; a direct connection can expose peer addressing and may fail across NAT or firewalls. No automatic acceptance, address rewriting, or transfer proxy in SaintIRCd. Harbor doesn't support DCC today. |
| Optional attachment service | Separately authenticated HTTPS service stores and serves bytes; IRC carries share links, not file bytes. | More predictable through firewalls and can serve ordinary clients with links. Costs storage and requires abuse handling, retention, and a clear access model. |

## Suggested order

1. Ship ordinary links as plain `PRIVMSG` text, without server fetches or previews. The Harbor smoke test checks that a sample link survives the round trip and appears in the recipient's chat; it does not download a file or check click handling.
2. If managed attachments are wanted, prototype a separate local service with authenticated upload, configurable file size and storage quotas, expiry/revocation, downloads as attachments, and explicit recipient access. Start with per-user shares rather than treating everyone in an IRC channel as permanently authorized. Expiring bearer links can be forwarded; they are not equivalent to identity-bound access.
3. If compatibility with legacy DCC matters, test it as an independent client feature with consent, no auto-open, and disclosure of the network metadata involved. Do not implement a transfer proxy by default.

Before shipping attachments, test with two different users that unauthorized reads fail, expired and revoked shares stop working, untrusted names cannot become filesystem paths or response headers, and uploads cannot stall IRC chat. Decide separately whether Harbor should show an attachment button; do not require a custom client for plain share links.

## Proposed Harbor workflow

1. Alice chooses **Attach** in a private conversation and signs in to the attachment service. Harbor uploads the selected file to that service, not to SaintIRCd. A failed upload sends no chat message.
2. The service stores the file with a size limit and expiry. Alice grants access to Bob's service account; an IRC nickname is a display name, not proof of account ownership.
3. Once the upload succeeds, Harbor sends a short download link in a normal private message. SaintIRCd only relays text. Keep the link and message within the IRC frame budget even after adding the sender prefix.
4. Bob opens the link and the service checks his account and the share's expiry or revocation before sending bytes. No automatic fetch, preview, download, or opening of files on receipt. A regular IRC client can use the link with a browser.

Start with direct shares only. Channel-wide sharing, preview generation, DCC, and public upload hosting are separate decisions. No attachment backend or button is implemented yet.
