# Tutorial: resume a broken download

[← Back to docs index](README.md)

A download that stopped halfway doesn't have to start over. ODM keeps what it has and continues from there.

## After a cut connection

When the connection drops, ODM retries on its own. In the progress window, the connection table shows **Retrying** and the reason. Usually the download goes on by itself once the connection is back.

If it gives up and shows **Error**:

1. Select the download in the list.
2. Click **Resume** on the toolbar (or right-click → **Resume Download**).

## After a crash or a restart

ODM saves each download's progress as it goes, so a Windows crash, a power cut or closing ODM loses at most the last moments.

1. Start ODM. The download is in the list under **Unfinished**.
2. Select it and click **Resume**.

## When the link has expired

Many sites hand out links that only work for a while, or only while you are signed in. Resuming then fails, because the old address no longer answers.

1. When Orbit asks for a new download link, choose **Yes**. You can bring up the prompt from the download's **Refresh download address** command. Choosing **No** returns to Orbit.
2. Orbit opens the source page in your default browser. The waiting capsule shows which file you need to download again.
3. When your browser extension hands over the new link, Orbit verifies the file and resumes it from the saved data. The extension shows the handoff and Orbit reopens the download progress window.

If Orbit catches a different file while it waits, the capsule closes and Orbit holds the new download. **Continue with new download** opens Download File Info and waits for you to start it. **Cancel** returns to the manager. **Try again** reopens the source page and waits for the original file.

You can also copy the new link into **Address** in **File Properties**, click **OK**, and choose **Resume**. **Copy** and **Open page** next to the source page let you copy or revisit that page.

The new address has to point at the same file. If it doesn't, ODM stops with **the file changed on the server**.

![File Properties with the download's address](images/help/resume-properties.webp)
*Paste the new link into Address, then resume.*

## When the file changed on the server

If the site replaced the file with a new version, the parts ODM has don't fit any more. Right-click the download and choose **Redownload** to start again from the beginning. A finished file is only replaced when the new download completes.

## When resuming isn't possible

Look at **Resume capability** in the progress window. **No** means the server can't send a file in parts. ODM then uses one connection, and a download that stops has to start over. For such servers, avoid stopping the download, and avoid a very low speed limit, which can make the server drop the connection.

## Next steps

- [Connections and resuming in detail →](connections-and-speed.md#resuming)
- [Troubleshooting →](troubleshooting.md)
- [Back to the docs index →](README.md)
