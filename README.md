# crystalX - a tabbed terminal with an X server inside

crystalX is a terminal with tabs, and an X11 server, in one
self-contained binary of about 10,000 lines of Rust. It starts with a
terminal running your shell. When you `ssh` somewhere from it and run an
X program there, the program's window opens as a new tab, next to the
terminal it came from, so text terminals and X programs sit side by
side in one window:

    $ ssh pi@raspberrypi        # X is forwarded by itself
    pi@raspberrypi:~ $ xedit notes.txt &
    pi@raspberrypi:~ $ xterm &

You don't need `-X` or `-Y`, or an X installation on your own machine.
crystalX has its own core fonts, colour names and cursors, and uses no
X11 libraries on any platform, at build time or run time. It runs the
stock Xt/Athena programs of a Linux distribution (xterm, also with
`-fa`, xedit, xclock, xcalc, xlogo, xeyes, xload, xgc, xfontsel). GTK,
Qt and GNOME aren't the aim.

It also runs the windowed programs of
[rp2350-native-linux](https://github.com/jvanderberg/rp2350-native-linux),
Linux on a Raspberry Pi RP2350 microcontroller: a terminal, a file
manager, a system monitor and games, which run on the board and show
their windows here over ssh. They are written with that project's
[`x11.h`](https://github.com/jvanderberg/rp2350-native-linux/blob/main/extras/lib/x11.h),
a single C header that speaks the X11 protocol itself, with no Xlib.
crystalX supports everything it uses: shapes, images, core fonts,
RENDER, cursors and the clipboard.

On a high-density screen everything is drawn at the screen's own
resolution rather than enlarged, while programs see an ordinary screen
of points, so nothing comes out small or blurry (see below).

It runs on macOS, and on Linux as a Wayland client: there the binary
links only libc and loads libwayland-client and libxkbcommon when it
starts, so building it needs nothing installed besides Rust. Windows
should work through the same crates; it compiles, but hasn't been run.

    cargo build --release
    ./target/release/crystalx

## Tabs

- **Terminals** run your login shell (`$SHELL`) through Alacritty's
  terminal emulator, in DejaVu Sans Mono, with 10,000 lines of history.
  Dragging selects text, a double click selects a word and a triple click
  a line. The wheel scrolls back, unless the program asked for the mouse
  (vim, less, mc); hold Shift to select anyway.
- **X programs** each get a tab. Their main window is resized to fill it.
  A program that can't be that size (xcalc, xclock) is centred instead.
  Dialogs float over their program's tab and take the keyboard while they
  are open. Menus show over everything, moved back inside the window if
  they would run off it. Closing an X tab asks the program to close the
  window, as a window manager's close button would.
- A tab's colour strip shows which terminal its X programs came from.
  Their tabs open right after it.

| Keys (macOS; Ctrl-Shift elsewhere) | What they do |
|---|---|
| Cmd-T | A new terminal |
| Cmd-W | Close the tab |
| Cmd-1 ... Cmd-8, Cmd-9 | That tab, the last tab |
| Cmd-Shift-] / [, Ctrl-Tab / Ctrl-Shift-Tab | The next or previous tab |
| Cmd-C / Cmd-V | Copy the terminal's selection; paste into the terminal |
| Cmd-Q | Quit |

The mouse's middle button, or Option-click on a Mac, pastes into a
terminal or an X program. In a terminal, Option is Meta (Alt-b, Alt-f
and the like work in the shell). In X programs it is Alt (Mod1), and Cmd
is Super (Mod4). The keyboard is a US layout.

### How the forwarding works

Each terminal tab is a display of its own, `:1`, `:2` and so on, all
served by the one server. That is how crystalX knows which terminal a
program came from. Its shell gets:

- `DISPLAY` and `XAUTHORITY`. Every connection must give crystalX's
  MIT-MAGIC-COOKIE-1, made afresh each time crystalX starts and kept in a
  private directory, so other users of the machine can't use the
  displays.
- An `ssh` first on `PATH` that runs the real one with
  `-o ForwardX11=yes -o ForwardX11Trusted=yes`, when you use it at a
  terminal (not when git or a script runs ssh), plus a stand-in for the
  one `xauth` command ssh uses, so ssh hands the remote programs' X
  connections over with the cookie. zsh and bash put it back first on
  `PATH` after macOS's `path_helper` reorders the path.

The remote machine needs `X11Forwarding yes` in its sshd configuration
(the default on most Linux distributions) and `xauth` installed, as for
any `ssh -X`. Local X programs, on Linux, work in a terminal tab too.

## As a plain X server

    crystalx --windows [:N] [--tcp [ADDR]]

`--windows` gives the X server alone. Each X window is a window of the
desktop, with the system's title bar, focus and clipboard, and anything
can connect to display `:N` (default 1):

    export DISPLAY=:1
    ssh -Y user@REMOTE xterm

Or let the remote machine connect directly (see the security note):

    crystalx --windows --tcp 0.0.0.0
    # on the remote machine:  DISPLAY=THIS-MACHINE:1 xterm

Moving, resizing, closing (the program gets `WM_DELETE_WINDOW` when it
asks for that, otherwise it is disconnected) and focus all work through
the desktop. Menus and popups are borderless windows that stay on top.
Cmd-Q quits, and Cmd-W closes a window.

## Options

    crystalx [--windows] [:N] [--tcp [ADDR]] [--scale N] [--depth N] [--headless [--size WxH]]
             [--no-primary] [--no-emulate-middle] [--verbose] [--trace]

| Option | What it does |
|---|---|
| `--windows` | The X server alone, each X window a window of the desktop (above) |
| `:N` | The display number: the socket `/tmp/.X11-unix/XN`. With `--windows` (default 1) it is the display; with tabs, terminals get displays from N up, and N itself is opened for other programs only if it is given. crystalX won't take a display in use, so it can run beside XQuartz's `:0` |
| `--tcp [ADDR]` | Also listen on TCP port 6000+N at ADDR, by default 127.0.0.1 |
| `--scale N` | Device pixels per X pixel, 1-4. By default it is the largest screen scale, rounded up: 2 on a Retina Mac or other high-density screen |
| `--headless` | No windows: draw in memory, driven by commands on stdin (see Testing) |
| `--size WxH` | The headless screen in X pixels (default 1920x1080) |
| `--depth N` | The screen's depth: 24 (TrueColor, the default), 4 (16 colours) or 2 (four greys); see Small screens |
| `--no-primary` | Don't copy the PRIMARY selection (what's selected) to the clipboard, only CLIPBOARD |
| `--no-emulate-middle` | Don't treat Option-click as the middle button (it does on macOS, by default) |
| `--verbose` | Log clients, font choices, tabs and protocol errors |
| `--trace` | And every request |

**Security.** X has no permissions inside a display: any client can read
other windows, the keyboard and the clipboard. In tabs, crystalX checks
the cookie above on every connection, including `:N` and TCP. With
`--windows` it checks nothing, so anyone who can reach its socket can
use the display. The Unix socket is only reachable on this machine. With
`--windows --tcp 0.0.0.0` anyone on the network can connect, so do that
only on a network you trust, or use `ssh -Y`, which needs nothing
exposed.

**The clipboard** is shared both ways. Copying in an X program puts the
text on the system clipboard, and so does selecting text (the PRIMARY
selection), unless `--no-primary` is given. Text copied outside becomes
both CLIPBOARD and PRIMARY, so a middle click in xterm pastes it. On
Linux this needs a compositor with the data-control protocol (wlroots
compositors, KDE, GNOME 47 and later); elsewhere the clipboard isn't
shared with X programs.

## High-density screens

Core X has no idea of scale. Xorg leaves it to the toolkits, so old
programs come out tiny. XQuartz doubles every pixel, so they come out
blurry. crystalX keeps everything in X pixels (points) as far as programs
can tell, but stores every window and pixmap at the scale, and draws
each request at that resolution:

- lines, rectangles, polygons and arcs are drawn from their geometry with
  the scale applied, not drawn small and enlarged;
- the server's own fonts (the core fonts xterm and xedit use) are drawn
  from TrueType outlines at the scale;
- RENDER's trapezoids, triangles, gradients and transforms are worked out
  at the scale too;
- what a program sends as pixels (PutImage, and RENDER glyphs drawn by
  the program, as Xft's are in `xterm -fa`) is enlarged, since that is
  all there is. The HIDPI extension below lets a program send its glyphs
  at full resolution, and programs written with `x11.h` (see above) do.

GetImage gives back X pixels, each one the device pixel at its centre, so
programs that read the screen back still work.

## The HIDPI extension

A program that draws its own TrueType text, as programs written with
`x11.h` do, sends the server images of its glyphs (RENDER glyphs). On a
2x screen those would be enlarged. HIDPI, an extension of crystalX's
own, fixes that with two requests, under the extension name `HIDPI`:

| Request | Minor | Layout | Effect |
|---|---|---|---|
| QueryVersion | 0 | 4 bytes: opcode, 0, length 1 | Reply: major (CARD16 at 8) = 1, minor (CARD16 at 10) = 0, scale (CARD32 at 12): device pixels per X pixel |
| SetGlyphSetScale | 1 | 12 bytes: opcode, 1, length 3, GLYPHSET, CARD32 scale (1-8) | That glyph set's images, origins and advances are in 1/scale X pixels |

`x11.h` asks for the scale, renders its glyphs at that many times the size
and marks its glyph sets with it. Programs written with it need no
change, and keep measuring and positioning in X pixels. On any other
server the extension isn't there and nothing changes. `X11_HIDPI=0`
turns it off, for comparison.

## Fewer bytes for programs far away

A program on another machine, such as a small board on Wi-Fi or one
reached through the browser, sends its pictures over a slow link. Two
more extensions of crystalX's own cut what that costs. There is nothing
like them in X today: the old LBX was dropped from X.Org in 2007. Each
is used only when QueryExtension finds it, so a program that knows them
works with any other X server too, and one that doesn't is unaffected.
`src/xext.rs` describes them byte by byte.

- **INDEXED-IMAGE** keeps palettes of up to 256 pixel values that the
  client names (SetPalette, FreePalette). Its PutImage sends a byte per
  pixel that picks from one: a quarter of a TrueColor image, for a
  program that draws in 256 colours anyway. The pixels are drawn as an
  ordinary PutImage draws them.
- **COMPRESS-REQUESTS** has one request, Compressed, holding whole
  ordinary requests as one LZ4 block. Each request inside is handled as
  if it had come on its own, with its own sequence number. It is offered
  only to clients on another machine (TCP from elsewhere, and every
  client in the browser), since locally it would cost more than it saves.

`x11.h` uses INDEXED-IMAGE for `x_image8`, and COMPRESS-REQUESTS when a
program defines `X11_LZ4`. A Doom frame from the board is 256 KB of
pixels, 64 KB of indices, and about 20 KB once compressed.

## Fonts

The core fonts are made from twelve DejaVu faces built in: Sans, Sans
Mono and Serif, each in regular, bold, oblique (italic) and bold
oblique. Font names are matched against a list of about 7,300 XLFD names
in the families programs ask for:

| Asked for | Drawn with |
|---|---|
| misc fixed, `fixed`, `6x13` ... `12x24`, adobe courier, b&h lucidatypewriter | DejaVu Sans Mono |
| adobe helvetica, b&h lucida, `variable` | DejaVu Sans |
| adobe times, adobe new century schoolbook, b&h lucidabright, bitstream charter | DejaVu Serif |
| adobe symbol (`adobe-fontspecific`: Greek and maths, xcalc's keys) | DejaVu Sans |

Each comes at pixel sizes 6-40 and 48-72, at 75 and 100 dpi, in
iso8859-1 and iso10646-1 (Symbol in its own encoding). With iso10646-1,
xterm's UTF-8 mode shows Latin, Greek, Cyrillic, box drawing, mathematical
operators and common symbols. `cursor` is the
standard cursor font (shown as the system's cursors) and `nil2` is
xterm's empty font.

`fonts.sh` rebuilds `fonts/` from DejaVu 2.37 (it checks the download's
SHA-256 and needs Python's fontTools). The fonts' licence is
`fonts/LICENSE`. Colour names are the X11 `rgb.txt` list.

## What it doesn't do

- **SHAPE.** Windows are always rectangles, so xeyes and oclock's round
  shapes come out as squares. xeyes draws on a black square.
- **Window managers.** The desktop is the window manager. X window
  managers, reparenting into frames and `_NET_WM` hints other than size
  limits and the title aren't supported.
- **Extensions besides RENDER, BIG-REQUESTS and crystalX's own** (HIDPI,
  INDEXED-IMAGE, COMPRESS-REQUESTS). No XKB,
  XInput, MIT-SHM, Composite, GLX or XRandR. GTK and Qt programs, which
  need several of these, won't start.
- **Keyboard layouts besides US**, and input methods.
- **Big-endian clients**, which are rare. They get a refusal message.
- **Placing windows on Wayland**, which doesn't let a program do it, so
  popups appear where the compositor chooses (on macOS crystalX uses the
  position the program gives). Nor does Wayland say where the pointer is
  outside crystalX's windows, so xeyes only follows it over them.
- **Visuals besides one per screen.** The screen is TrueColor at depth 24,
  or with `--depth` a fixed palette (see below). Pixmaps can have any
  depth RENDER needs (1, 4, 8, 15, 16, 24, 32), but 8-bit pseudo-colour
  programs won't run, and there are no see-through (depth 32) windows.

## Small screens: depths 2 and 4

`--depth 4` makes the screen StaticColor with the 16 VGA colours (in the
Linux console's order), and `--depth 2` StaticGray with four greys, for
a display whose framebuffer has room for no more. Colours a program asks
for get the nearest entry. Images of those depths have 8 bits a pixel.
Nothing is anti-aliased: a palette has no colours between two others, so
a pixel is drawn when it is over half covered, and RENDER composites onto
the screen the same way. `x11.h` programs see no RENDER there and draw
the plain way.

    crystalx :5 --headless --size 640x480 --scale 1 --depth 4

## Testing

`--headless` makes no windows: windows are drawn in memory, and commands
on stdin stand in for the mouse and keyboard:

| Command | What it does |
|---|---|
| `list` | Print the top-level windows: id, geometry, mapped, title |
| `dump DIR` | Save each shown top level as `DIR/<id>.png`, at the scale |
| `move X Y` | Move the pointer to (X, Y) on the screen |
| `down B`, `up B`, `click B` | Press or release mouse button B, or both |
| `key [ctrl+][shift+][alt+]NAME` | Press and release a key: `a`, `Return`, `F1`, `ctrl+s` |
| `type TEXT` | Type the text (US keyboard characters) |
| `focus ID` | Give a top level the keyboard |
| `mods [shift] [ctrl] [alt]` | Hold modifiers for what follows; with none, let go |
| `quit` | Stop |

For example:

    (sleep 3; echo 'type ls'; echo 'key Return'; sleep 1; echo 'dump out'; echo quit) |
        crystalx :5 --headless &
    DISPLAY=:5 xterm

The same commands work on stdin with a window. The tabbed window adds
its own, which go through the same paths as the mouse and keyboard:

| Command | What it does |
|---|---|
| `snap FILE` | Save the whole window as a PNG, at the scale |
| `tabs` | Print the tabs, which one is active, and where the keyboard goes |
| `tab N`, `newtab`, `close` | Show tab N; open a terminal; close the tab shown |
| `send TEXT` | Type into the terminal shown (`\n`, `\r`, `\t`, `\e` for control characters) |
| `point X Y`, `press B`, `release B` | The pointer, in points from the window's top left, and a button |
| `focused 1` / `focused 0` | As if the window got or lost the system's focus |
| `resize W H` | Ask for a window size, in points |

## Layout

| File | What it is |
|---|---|
| `main.rs` | Options, start-up, the headless loop |
| `tabs.rs` | The tabbed window (winit, softbuffer): the tab bar, X windows in tabs, input, the clipboard (arboard) |
| `term.rs` | A terminal tab: alacritty_terminal and its pty, drawing, keys and the mouse |
| `auth.rs` | Each terminal's environment: its display, the cookie, the `ssh` and `xauth` wrappers |
| `ui.rs` | Drawing for crystalX's own window: rectangles, text, putting a frame on the screen |
| `gui.rs` | `--windows`: each X window a window of the desktop |
| `net.rs` | Sockets, one reader and one writer thread per client |
| `server.rs` | Clients, the request dispatch, atoms, properties, selections, colours |
| `window.rs` | The window tree, events, grabs, focus, cursors, composing a top level for display |
| `draw.rs` | Pixmaps, GCs and the core drawing requests |
| `raster.rs` | The rasteriser: spans, raster ops, clipping, polygons, anti-aliasing, strokes, arcs |
| `font.rs` | The core fonts: the XLFD list, matching, glyphs from the built-in faces |
| `render.rs` | RENDER, and HIDPI |
| `xext.rs` | INDEXED-IMAGE and COMPRESS-REQUESTS |
| `keymap.rs`, `colors.rs` | The keyboard map, and colour names |
| `visual.rs` | The screen's visual: TrueColor, or the palette of depth 2 or 4 |
| `control.rs`, `png.rs` | The stdin commands, and saving PNGs |
| `platform.rs` | Where the pointer is outside our windows, and the system's beep (macOS) |
| `fonts.sh`, `fonts/` | Cuts the built-in faces from DejaVu |

## Licence

MIT (`LICENSE`). The built-in DejaVu fonts have their own free licence
(`fonts/LICENSE`), and `src/rgb.txt` comes from X.Org under its MIT-style
licence. LZ4 decompression is the `lz4_flex` crate (MIT).
