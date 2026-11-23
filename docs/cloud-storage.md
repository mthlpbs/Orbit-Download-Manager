# Cloud storage with rclone

Open **Preferences → Cloud** or **Settings → Cloud**. Select **Auto-detect** to find an
installed rclone, **Choose path** to select an executable, or **Download automatically** to
install a managed copy. Orbit downloads the current Windows package for your processor and
checks the SHA-256 published by rclone. **Check for updates** shows the latest release.
**Install or update rclone** updates the managed copy.

Orbit uses the location reported by **rclone config file** by default. Choose a different
configuration file if you manage separate profiles. Select **Reset to default** to go back.
Tokens and provider passwords live in rclone's configuration. An encrypted configuration
can be opened when rclone has access to its password through the usual rclone environment.

Choose **Add new cloud**, select a provider, and fill in the required fields. Advanced
options are available below the basic fields. For a provider such as Drive or Dropbox,
answer rclone's browser authorization prompt, authorize access in the browser, and return
to Orbit to finish the remaining prompts and save the remote. **Test connection** checks
that rclone can list the remote. Removing a remote removes its configuration entry. Use
the browser's **Delete** action to remove files or folders.

## Browse and transfer

Select **Cloud** on the main toolbar or press **Ctrl+Shift+L**. Choose a remote and a folder.
Use the breadcrumbs or **Back**, **Forward**, and **Up** to navigate. Click a column header
to sort, and use the filter to search the current folder. Use Ctrl-click, Shift-click, or
Ctrl+A to select files and folders.

- **Download** asks for a local folder and queues one native download per file, including
  files inside selected folders. The main queue controls concurrency and shows speed,
  remaining time, and pause and resume. Local names are made safe for Windows, and the
  engine numbers colliding filenames.
- **Upload** accepts files or folders selected in a picker or dropped on the file list.
  The **Uploads** panel and main queue show the same transfers. Cancel stops the current
  attempt. Retry checks the destination again and skips matching files. Upload stops if a
  different file already exists under the destination name.
- **Copy public link** asks the provider to create or return a publicly shareable URL.
  Providers differ in whether they support links, quota reporting, or other operations.

Orbit starts a read-only, password-protected rclone HTTP server on 127.0.0.1 for each active
download. Orbit closes the server after the attempt and starts a new one if you resume.
The queue stores the cloud path and the configuration file so it can reach the same source
after a restart. List results arrive as rclone reports them. Sorting and filtering apply to
the entries received so far.

## Troubleshooting

- If Orbit cannot find rclone, select **Re-detect** or browse to the correct executable.
- If a remote fails its connection test, confirm the selected configuration file, then use
  **Edit** to update the provider credentials or reauthorize the account.
- If browser authorization stalls, cancel the attempt, close any other active rclone OAuth
  setup, and start again. Orbit stages provider setup and writes it to the chosen config
  when you select **Save remote**.
- If a resumed download reports that the file changed, check the remote copy before
  starting a new download.
- Public MEGA shares handed over from the browser use Orbit's built-in MEGA downloader.
  Keep the full link including its decryption fragment. Password-protected shares and
  account-only URLs need a public link. Transfer quotas may temporarily prevent resuming.
