# eukhe-tern

`eukhe-tern` is a native [Tern](https://stencil.so/tern) interface for [Eukhe](https://github.com/gildrb/eukhe), a coding agent and embeddable runtime with built-in mutation testing.

Tern renders the editor, transcript, image previews, tool results and model picker. Eukhe runs the session, calls the model and executes tools. The two processes communicate over `eukhe --mode rpc`.

## Install

The frontend runs on the same host as Eukhe. Installation from source requires Rust 1.88 or later.

```sh
curl -fsSL https://eukhe.com/install | sh
curl -fsSL https://stencil.so/tern.sh | sh
cargo install --git https://github.com/gildrb/tern-eukhe --locked
```

Prebuilt [releases](https://github.com/gildrb/tern-eukhe/releases) include `SHA256SUMS` for Linux and macOS on x64 and arm64.

For a local checkout, `cargo install --path . --locked` builds the same binary. `EUKHE_BIN` selects the backend if `eukhe` is not on `PATH`.

## Use

Inside a Tern pane, `eukhe` opens the native interface when it finds `eukhe-tern` on `PATH`. `EUKHE_TERN_BIN` overrides the frontend path. `eukhe --tui` opens the built-in terminal interface. With older versions of Eukhe, use `TERN_TSP=0 eukhe`.

```sh
eukhe-tern                  # new session
eukhe-tern --resume <id>    # reopen a session in this workspace
eukhe-tern --no-session     # in-memory session
```

`--resume` without a selector opens Eukhe’s interactive session browser. An ID from another workspace starts a fork here. A full session path reopens the saved session instead.

The directory control opens Tern's workspace picker. A saved session reopens in the selected directory. An in-memory session starts over there.

<p align="center">
  <img src="docs/screenshots/light-quote.png" width="720" alt="Empty eukhe-tern session in light mode: a centered quote above the composer">
  <img src="docs/screenshots/dark-quote.png" width="720" alt="Empty eukhe-tern session in dark mode: the same quote in the Forge grays">
  <br><i>The empty session, light and dark.</i>
</p>

`/` opens the command list. `@` searches workspace files. Tool cards group the command, output and status with the reply. A prompt sent while Eukhe is working steers the current turn.

<p align="center">
  <img src="docs/screenshots/light-chat.png" width="720" alt="eukhe-tern chat in light mode: the prompt, one Worked run with a thinking step and Bash tool, the reply and the composer">
  <img src="docs/screenshots/dark-chat.png" width="720" alt="eukhe-tern chat in dark mode: the same turn in the Forge grays">
  <br><i>A turn in chat: thinking, Bash tool, reply.</i>
</p>

## Images and text

Paste a screenshot or drop an image file into the pane. The composer accepts PNG, JPEG, GIF and WebP, with a combined limit of 50 MiB. An image can be sent without a caption. Select a preview to zoom, or use the controls beside it to copy or remove the attachment.

Images returned by tools appear in the transcript, including when a saved conversation reopens. Select a screenshot to zoom or copy it. Previews use the image data in the session, not paths or links in the reply.

Copying an image uses the clipboard on the machine running `eukhe-tern`: the macOS pasteboard, `wl-copy` on Wayland or `xclip` on X11. It is disabled over SSH. Text copies go through Tern.

Long pastes appear as text attachments. Eukhe receives the original text, not the label. If Eukhe rejects a prompt, the draft and attachments return to the composer.

## Keys

| Key | Action |
| --- | --- |
| `Enter` | Accept completion or picker row, or send |
| `Tab` | Accept the selected `/` or `@` suggestion; cycle provider scope in the model picker |
| `Ctrl+P` / `Alt+P` | Open the model picker |
| `Ctrl+G` / `Ctrl+T` | Inspect context / session usage |
| `Shift+Tab` | Cycle thinking effort |
| `Up` / `Down` | Move the picker or completion selection, else history |
| `Left` / `Right` | Cursor movement; step the thinking slider in the model picker |
| `Shift+Enter` / `Alt+Enter` / `Ctrl+J` | Newline |
| `Ctrl+C` | Abort the running turn, or quit when idle |
| `Ctrl+D` | Quit when the composer is empty |
| `Esc` | Close completion or overlay, interrupt a turn, or clear the draft |
| `Home` / `End` | Cursor to line start / end |
| `Ctrl+U` / `Ctrl+W` | Delete before cursor / delete word |
| `Ctrl+Z` | Undo draft edits (native Tern undo) |

In the usage panel, `r` refreshes session stats.

## Slash commands

`Ctrl+P` or a click on the model name opens the picker. Search by model, provider or both, in any order: `/model codex astra` starts with that filter. Select a row, adjust reasoning effort, then choose **Use model** or press `Enter`. A phone tap uses the row immediately. `Ctrl+R` reloads the catalog.

`/usage` shows token counts, cache use and cost. `/context` shows the remaining window and workspace. `/compact` asks Eukhe to compact the conversation.

`/clear` clears only the display. `/new` starts a new session. `/help` lists the controls and `/quit` exits. Eukhe also supplies commands from skills and prompt templates.

## Limitations

The interface requires a Tern pane. Native previews require blob support, at most 16 MiB per image and at most 4096 pixels on either side. Larger accepted images appear as file attachments. Image interpretation depends on the selected model.

Each process owns one session. The RPC backend does not provide the daemon's scheduling or heartbeat controls.

## Credits

Built in Rust with [Tern's Surface Protocol SDK](https://docs.rs/tern-sdk) and [Eukhe](https://github.com/gildrb/eukhe).

## License

MIT. See [LICENSE](LICENSE).
