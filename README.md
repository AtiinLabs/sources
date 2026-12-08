# AtiinLabs Sources

First-party source plugins for [Ito](https://github.com/AtiinLabs/Ito): plugins that connect the app to reading services you run or subscribe to.

Each plugin is a Rust crate compiled to WebAssembly (`wasm32-unknown-unknown`) with the [`ito-rs`](https://github.com/AtiinLabs/ito-rs) SDK and packaged by [`ito-pkg`](https://github.com/AtiinLabs/ito-pkg).

## Add the repository to Ito

In Ito, open **Browse**, tap the globe button (**Repositories**), choose **Add Repository** and enter:

```
https://atiinlabs.github.io/sources
```

Then install the plugins you want from the repository.

## Plugins

| Plugin | Type | Service |
|---|---|---|
| [Komga](plugins/komga) | manga | [Komga](https://komga.org), a self-hosted comics and manga server |
| [Kavita](plugins/kavita) | manga | [Kavita](https://www.kavitareader.com), a self-hosted reading server for manga, comics and books |
| [Suwayomi](plugins/suwayomi) | manga | [Suwayomi](https://suwayomi.org), a self-hosted manga server with installable source extensions |

### Komga

Reads the libraries of your own Komga server.

1. Install **Komga** from this repository.
2. Open it in Browse and tap the settings button.
3. Enter your **Server URL** (for example `https://komga.example.com`) and an **API key**. Create the key in Komga under *Account settings → API keys*. If you would rather sign in with an account, leave the API key empty and fill in **Username** and **Password**; an API key wins when both are set.

The API key and password are stored as secrets, and a change in the settings applies to the next request without reinstalling the plugin. Komga 1.4.1 requires Ito 1.9 or later (plugin ABI 3). The plugin needs Komga 1.19 or later (1.20 for API keys) and metadata fixtures were captured from Komga 1.29; the account, collection and server features were checked on Komga 1.30.

What it does:

- **Home**: Keep reading, On deck, Recently added, Recently updated and All series, plus one section per library when the server has several. Empty sections are left out.
- **Browse and search**: every library, and full-text search across the series you can see.
- **Details**: title, summary, authors (writers and pencillers), genres and tags, status and reading direction.
- **Chapters**: a series' books, newest first. Books Komga has not analysed, unsupported formats and books whose files are gone are left out. Image archives, PDFs and image-based EPUBs use the page reader; reflowable text EPUBs use the text reader. A series can mix these formats without changing its saved identity.
- **Text EPUBs**: follows the WebPub manifest's reading order, preserves text and inline-image order, and loads images through the same credential-isolated image path. Resource paths are confined to the book on your configured server. Text conversion retains paragraphs and preformatted whitespace, not the EPUB's CSS layout, scripting or interactive content.
- **Covers and pages** use stable, plugin-owned `ito://` locators and your current credentials, so a server-address change needs no plugin reinstall. Hosts supporting native image requests fetch bytes outside WASM using transient URL/header descriptors and the configured server origin; older hosts retain the legacy byte handler. Credentials are not stored in page metadata.

- **Read completion**: exposes an idempotent book-completion notification for supporting hosts. It sends only `completed: true`; partial-page updates, unread/reset operations, and other user metadata are not sent. Durable retries and confirmation after account/settings changes belong to the host. Older hosts remain read-only.

- **Settings check**: on supporting hosts, the settings screen points out a missing server URL or incomplete sign-in as you type, and **Test connection** checks the address and sign-in shown with read-only requests, including a newly typed API key or password before you save it. It tells you which account is signed in and whether it is an administrator. Nothing is saved or changed on the server. Older hosts show the settings as before.
- **Server Access**: Ito asks you to approve your Komga server, together with the account you entered, before any sync, management page, action or image request reaches it. Changing the API key, username or password asks again.
- **Sync**: read state and page progress go both ways, and Ito's categories map onto Komga's collections. Collections are shared by everyone on the server and only administrators can change them, so category sync needs an administrator account. It never touches a collection Ito doesn't manage, never rewrites a collection that hides some of its series from your account, and can't remove the last series of a collection (Komga refuses an empty one). Komga has no library membership or bookmarks, so those aren't synced.
- **Actions**: mark a series read or unread. Administrators can also scan, deep scan, analyze, refresh the metadata of or empty the trash of a library, analyze or refresh the metadata of a series or book, and clear Komga's task queue (which affects every user). Komga only queues these jobs, so Ito reports them as started, never finished. Accounts that aren't administrators see them disabled.
- **Manage Server**: Libraries, Collections, Read lists, Account (your user, roles and the comment and date of each API key, never a key's value) and Server (version and task queue, for administrators), plus a link to Komga's web app.

### Kavita

Reads the libraries of your own Kavita server.

1. Install **Kavita** from this repository.
2. Open it in Browse and tap the settings button.
3. Enter your **Server URL** (for example `https://kavita.example.com`) and an **API key**. Create the key in Kavita under *User settings → Manage auth keys*. If you would rather sign in with an account, leave the API key empty and fill in **Username** and **Password**; an API key wins when both are set.

The API key and password are stored as secrets, and a change in the settings applies to the next request. Browsing works as soon as the server is set; Ito asks you to approve your server under **Server Access** before sync, Manage Server, actions, covers or pages reach it. Changing the API key, username or password asks again. Kavita 1.0.0 requires Ito 1.9 or later (plugin ABI 3) and was checked with Kavita 0.9.1.

What it does:

- **Home**: On deck, Recently added, Recently updated and Want to read, then All series and one section per library when the server has several.
- **Browse and search**: every library, your Want to Read list, and a search by series name.
- **Details**: title, summary, writers and pencillers, genres and tags, publication status and age rating. Kavita keeps the reading direction in your reader settings, so Ito's default applies.
- **Chapters**: each Kavita chapter is one Ito chapter, newest first. A file that is a whole volume appears as `Volume N`; chapters keep their number and the number of the volume they sit in; specials have no number. Image archives and PDFs use the page reader; EPUBs use the text reader, which keeps paragraphs and images in order.
- **Covers and pages** use plugin-owned `ito://` locators with no key in them; the key is added only when Ito loads the image.
- **Sync**: read state and page progress go both ways, Want to Read is your Ito library (adding a title in Ito adds it to Kavita's list and removing it in Ito removes it from that list), and Ito's categories map onto your own Kavita collections. Collections change one series at a time, so Ito never rewrites members it cannot see, and it won't take a collection's last series (Kavita would delete the collection). Page bookmarks aren't synced: Kavita's are per page, Ito's are per chapter.
- **Actions**: mark a series read or unread (Kavita may update the trackers you linked in Kavita, such as AniList or MyAnimeList), add or remove it from Want to Read, add it to one of your collections or reading lists. Administrators can also scan, refresh the metadata of or analyze a series, scan or refresh a library (optionally forced), scan every library, back up the database, analyze files, clear the cache and clean up. Kavita only queues these jobs, so Ito reports them as started, never finished. Accounts that aren't administrators see them disabled.
- **Manage Server**: Libraries, Collections, Reading lists, Want to Read, Account (your user, roles and the name and dates of each auth key, never a key's value) and Server (version, statistics and scheduled jobs, for administrators), plus a link to Kavita's web app.
- **Settings check**: **Test connection** names the signed-in account, says whether it is an administrator and when an API key expires. With a username and password it really signs in, and may remember the account key Kavita answers with; it doesn't change your library or reading data.

### Suwayomi

Reads and manages your own Suwayomi server.

1. Install **Suwayomi** from this repository.
2. Open it in Browse and tap the settings button.
3. Enter your **Server URL** (for example `http://192.168.1.20:4567`) and choose the **Sign-in mode** your server uses: *None*, *Basic authentication*, *Simple login* or *UI login*. For the last three, fill in **Username** and **Password**.

The password is stored as a secret, and a change in the settings applies to the next request. Browsing works as soon as the server is set; Ito asks you to approve your server (and the account you entered) under **Server Access** before sync, Manage Server or actions reach it. Suwayomi 1.1.0 requires Ito 1.9 or later and was checked with Suwayomi-Server 2.4.

What it does:

- **Browse and search**: Home shows library updates, what you are reading and your library. The settings choose which source languages to offer and which sources (up to eight) to pin; each pinned source gets a Popular listing, a Latest listing where the source has one, and its own search filters. Adult sources are hidden unless you turn them on.
- **Sync**: library membership, categories, read state, page progress and bookmarks, in both directions. Only the categories you map in Ito are changed on the server.
- **Actions**: download titles on the server, remove them from its queue or delete its downloads, refresh a title from its source, change a title's server categories, search and manage the server's trackers, and export, validate or restore server backups.
- **Manage Server**: Server downloads, Library update, Extensions, Extension stores, Source preferences, Server backups and Server trackers.
- **Settings check**: **Test connection** reports the server's version and whether the sign-in mode you chose is the one it uses. Nothing is saved.

## Build locally

You need Rust with the WebAssembly target and `ito-pkg`, pinned to the revision CI uses:

```sh
rustup target add wasm32-unknown-unknown
cargo install --git https://github.com/AtiinLabs/ito-pkg --rev 4755bc8477f29d41bac260b416f44765fb489d0e --locked
```

Then, in a plugin's directory:

```sh
cd plugins/komga
cargo test          # unit tests; they run on your machine and need neither Ito nor a server
ito-pkg pack        # builds the wasm and writes komga.ito
ito-pkg verify komga.ito
```

To try a build in Ito, serve it as a local repository:

```sh
mkdir -p /tmp/ito-repo/packages
cp plugins/komga/komga.ito /tmp/ito-repo/packages/
ito-pkg repo --input /tmp/ito-repo/packages --output /tmp/ito-repo/public --url http://localhost:8080 --name "AtiinLabs (local)"
ito-pkg serve --path /tmp/ito-repo/public --port 8080
```

Add `http://localhost:8080` as a repository in Ito. Use `localhost` in the iOS Simulator and your computer's LAN address on a device; `--url` must match the address you add.

## Publishing

Pushing to `main` runs the tests, packs every plugin under `plugins/`, builds the repository index and deploys it to GitHub Pages (the `gh-pages` branch) with [`.github/workflows/build.yml`](.github/workflows/build.yml). Pull requests run the same steps without deploying.

When you change a plugin, bump `version` in its `manifest.json` and in its `Cargo.toml`: Ito only offers an update when the version changes.

## License

[MIT](LICENSE)
