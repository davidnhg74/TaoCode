# Publishing integrations — what is actually involved

Status: **none of this is built.** This file exists so the constraints are
written down once, with sources, instead of being re-researched each time
someone asks. Checked 2026-12-12; every one of these providers changes terms
often, so re-check before building.

## The shared blocker

YouTube, Facebook, X and LinkedIn are all **OAuth2 with refresh tokens**.

Tao Code today stores exactly one static bearer token (the Chutes key) in the
OS keychain. It has no authorization-code flow, no token refresh, no per-
provider token storage, and no way to prompt for consent in a browser.

That is **one piece of work, not four**. Adding a fifth or sixth platform after
it exists is configuration. Adding the first one is the whole feature. Anyone
scoping this should scope the OAuth layer, not the integrations.

Each integration itself belongs in an **MCP server**, not in Tao Code. The MCP
client already merges third-party tools into the agent loop, so a publishing
server needs no change to this codebase once tokens are solved.

## Per-platform constraints

| Platform | Auth | Gate | Note |
|---|---|---|---|
| LinkedIn (profile) | OAuth2 | none — self-serve | easiest of the four |
| LinkedIn (company Page) | OAuth2 | review | Community Management API |
| YouTube | OAuth2 | none | quota is the real limit |
| X | OAuth2 | none | no free tier any more |
| Facebook Page | OAuth2 | **App Review** | hardest; weeks |

### LinkedIn

The *Share on LinkedIn* product grants `w_member_social` and is typically
granted immediately — posting to your own profile needs no partner approval.
Posting to a company Page needs `w_organization_social` through the Community
Management API, which is reviewed. Reading posts (`r_member_social`) is
restricted and effectively closed.

Access tokens reportedly last 60 days, refresh tokens 365. Refresh may require
partner-level access; unconfirmed. **A 60-day token means a re-auth flow is not
optional** — it will expire during normal use.

### YouTube

The quota, not the auth, is the limit, and **the official docs contradict
themselves**: the quota calculator puts `videos.insert` at 1600 units against
10,000/day (about six uploads a day), while the reference page describes 100
calls/day in a separate bucket. Do not plan against either number — read the
Quotas page in the API Console for the actual project limits.

### X

**There is no free tier for new developers.** X moved to pay-per-use on
2026-02-06; legacy Basic and Pro subscribers were migrated off during 2026.
Reported rates differ by source, around $0.015 per post written and $0.005 per
post read, with a 3M post-read monthly cap before Enterprise. All of these are
third-party blogs — confirm on X's own pricing page.

### Facebook

Page publishing needs `pages_manage_posts`, which requires App Review. Expect
weeks, and expect scrutiny of what the app does.

## The objection worth repeating

**Publishing APIs move finished files. They do not make them.**

The request these came from was modernising books and videos, including
AI-generated video with a cloned voice. None of these four APIs does any of
that. `videos.insert` uploads a file that already exists. The production gap —
video assembly, text-to-speech voice cloning — is separate vendors and separate
work, and it is the actual bottleneck. Solving publishing first would deliver
a way to upload nothing.

For a beauty / permanent-makeup audience specifically, Instagram is likely to
matter more than X. That is an assumption about audience, not a measurement —
check the channel's own analytics before spending effort on either.

## Sources

- <https://developers.google.com/youtube/v3/determine_quota_cost>
- <https://developers.google.com/youtube/data/reference/rest/v3/videos/insert>
- <https://learn.microsoft.com/en-us/linkedin/marketing/community-management/shares/posts-api>
- <https://learn.microsoft.com/en-us/linkedin/marketing/increasing-access>
