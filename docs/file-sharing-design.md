# File sharing after core IRC compatibility

**Proposal only.** SaintIRCd currently has no upload API, storage, file-transfer negotiation, or attachment UI. Get reliable chat across Harbor and a second independent client before choosing a transfer feature.

| Approach | SaintIRCd's role | Tradeoffs |
| --- | --- | --- |
| Paste a link | Deliver normal `PRIVMSG` text; never fetch the link | Works with the existing wire format and needs no server storage. Link privacy and availability depend on the host chosen by the sender. |
| Client-to-client DCC | For a future compatibility experiment, relay the signaling as ordinary IRC traffic. The clients would decide whether to offer or accept transfers. | Requires support on both ends; a direct connection can expose peer addressing and may fail across NAT or firewalls. No automatic acceptance, address rewriting, or transfer proxy in SaintIRCd. Harbor doesn't support DCC today. |
| Optional attachment service | Separately authenticated HTTPS service stores and serves bytes; IRC carries share links, not file bytes. | More predictable through firewalls and can serve ordinary clients with links. Costs storage and requires abuse handling, retention, and a clear access model. |

## Suggested order

1. Verify ordinary HTTPS link delivery without server fetches or previews. Keep links as text for clients that don't render them.
2. If managed attachments are wanted, prototype a separate local service with authenticated upload, configurable file size and storage quotas, expiry/revocation, downloads as attachments, and explicit recipient access. Start with per-user shares rather than treating everyone in an IRC channel as permanently authorized. Expiring bearer links can be forwarded; they are not equivalent to identity-bound access.
3. If compatibility with legacy DCC matters, test it as an independent client feature with consent, no auto-open, and disclosure of the network metadata involved. Do not implement a transfer proxy by default.

Before shipping attachments, test with two different users that unauthorized reads fail, expired and revoked shares stop working, untrusted names cannot become filesystem paths or response headers, and uploads cannot stall IRC chat. Decide separately whether Harbor should show an attachment button; do not require a custom client for plain share links.
