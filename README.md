# crystalX - a small, portable X server

crystalX is an X11 server in about 7,400 lines of Rust, in one
self-contained binary. It shows each X window as a window of the desktop
it runs on, with that desktop's title bars, focus and clipboard, so X
programs on another machine (over SSH) sit among your own windows. It needs no X installation: the core fonts, the colour names
and the cursor font are built in, and it uses no X11 libraries on any
platform, at build time or run time.

It covers what [`x11.h`](https://github.com/jvanderberg/rp2350-native-linux/blob/main/extras/lib/x11.h), the small X client library of
[rp2350-native-linux](https://github.com/jvanderberg/rp2350-native-linux),
uses (shapes, images, core fonts, RENDER, cursors, the clipboard) and enough of the rest for the stock
Xt/Athena programs of a Linux distribution: xterm (also with `-fa`),
xedit, xclock, xcalc, xlogo, xeyes, xload, xgc, xfontsel. GTK, Qt and
GNOME aren't the aim.

On a high-density screen everything is drawn at the screen's own
resolution rather than enlarged, while programs see an ordinary screen
of points, so nothing comes out small or blurry (see below).

It runs on macOS, and on Linux as a Wayland client: there the binary
links only libc and loads libwayland-client and libxkbcommon when it
starts, so building it needs nothing installed besides Rust. Windows
should work through the same crates; it type-checks, but hasn't been run.

    cargo build --release
    ./target/release/crystalx           # display :1

Then, from a terminal on the same machine:

    export DISPLAY=:1
    ssh -Y user@REMOTE xterm

`ssh -Y` gives the remote machine's programs a display that ends at
crystalX. Or let the remote machine connect directly (see the security
note below):

    ./target/release/crystalx --tcp 0.0.0.0
    # on the remote machine:  DISPLAY=THIS-MACHINE:1 xterm

## Options

    crystalx [:N] [--tcp [ADDR]] [--scale N] [--headless [--size WxH]]
            [--no-primary] [--no-emulate-middle] [--verbose] [--trace]

| Option | What it does |
|---|---|
| `:N` | The display number (default 1): the socket `/tmp/.X11-unix/XN`. crystalX won't take one in use, so it can run beside XQuartz's `:0` |
| `--tcp [ADDR]` | Also listen on TCP port 6000+N at ADDR, by default 127.0.0.1 |
| `--scale N` | Device pixels per X pixel, 1-4. By default it is the largest screen scale, rounded up: 2 on a Retina Mac or other high-density screen |
| `--headless` | No windows: draw in memory, driven by commands on stdin (see Testing) |
| `--size WxH` | The headless screen in X pixels (default 1920x1080) |
| `--no-primary` | Don't copy the PRIMARY selection (what's selected) to the clipboard, only CLIPBOARD |
| `--no-emulate-middle` | Don't treat Option-click as the middle button (it does on macOS, by default) |
| `--verbose` | Log clients, font choices and protocol errors |
| `--trace` | And every request |

**Security.** X has no permissions inside a display: any client can read
other windows, the keyboard and the clipboard. crystalX doesn't check
authorisation cookies, so anyone who can reach its socket can use the
display. The Unix socket is only reachable on this machine. With
`--tcp 0.0.0.0` anyone on the network can connect, so do it only on a
network you trust, or use `ssh -Y`, which needs nothing exposed.

## Using it

- Each top-level X window is a desktop window with the system's title bar.
  Moving, resizing, closing (the program gets `WM_DELETE_WINDOW` when it
  asks for that, otherwise it is disconnected) and focus all work through
  the desktop. Menus and popups (override-redirect windows) are borderless
  windows that stay on top.
- On a Mac, Cmd-Q quits crystalX and Cmd-W closes the window. On Linux it
  needs a Wayland session (`WAYLAND_DISPLAY`); it won't run inside an X
  session. Option-click
  is the middle button (pasting in xterm). The trackpad or wheel scrolls,
  one X click (buttons 4-7) per 15 points.
- The clipboard is shared both ways. Copying in an X program puts the text
  on the system clipboard, and so does selecting text (the PRIMARY selection),
  unless `--no-primary` is given. Text copied outside becomes both
  CLIPBOARD and PRIMARY, so a middle click in xterm pastes it. On Linux
  this needs a compositor with the data-control protocol (wlroots
  compositors, KDE, GNOME 47 and later); elsewhere the clipboard isn't
  shared.
- The keyboard is a US layout. Option isn't a compose key: it is Alt
  (Mod1); Cmd is Super (Mod4).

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
  at full resolution, and `x11.h` does.

GetImage gives back X pixels, each one the device pixel at its centre, so
programs that read the screen back still work.

## The HIDPI extension

`x11.h` draws its TrueType text itself and sends the glyph images to the
server as RENDER glyphs. On a 2x screen those would be enlarged. HIDPI
fixes that with two requests, under the extension name `HIDPI`:

| Request | Minor | Layout | Effect |
|---|---|---|---|
| QueryVersion | 0 | 4 bytes: opcode, 0, length 1 | Reply: major (CARD16 at 8) = 1, minor (CARD16 at 10) = 0, scale (CARD32 at 12): device pixels per X pixel |
| SetGlyphSetScale | 1 | 12 bytes: opcode, 1, length 3, GLYPHSET, CARD32 scale (1-8) | That glyph set's images, origins and advances are in 1/scale X pixels |

`x11.h` asks for the scale, renders its glyphs at that many times the size
and marks its glyph sets with it. Programs need no change, and keep
measuring and positioning in X pixels. On any other server the extension
isn't there and nothing changes. `X11_HIDPI=0` turns it off, for
comparison.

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
- **Extensions besides RENDER, BIG-REQUESTS and HIDPI.** No XKB,
  XInput, MIT-SHM, Composite, GLX or XRandR. GTK and Qt programs, which
  need several of these, won't start.
- **Keyboard layouts besides US**, and input methods.
- **Big-endian clients**, which are rare. They get a refusal message.
- **Placing windows on Wayland**, which doesn't let a program do it, so
  popups appear where the compositor chooses (on macOS crystalX uses the
  position the program gives). Nor does Wayland say where the pointer is
  outside crystalX's windows, so xeyes only follows it over them.
- **Visuals other than TrueColor at depth 24.** Pixmaps can have any depth
  RENDER needs (1, 4, 8, 15, 16, 24, 32), but 8-bit pseudo-colour
  programs won't run, and there are no see-through (depth 32) windows.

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

The same commands work on stdin without `--headless`.

## Layout

| File | What it is |
|---|---|
| `main.rs` | Options, start-up, the headless loop |
| `gui.rs` | Desktop windows (winit), drawing to them (softbuffer), input, the clipboard (arboard) |
| `net.rs` | Sockets, one reader and one writer thread per client |
| `server.rs` | Clients, the request dispatch, atoms, properties, selections, colours |
| `window.rs` | The window tree, events, grabs, focus, cursors, composing a top level for display |
| `draw.rs` | Pixmaps, GCs and the core drawing requests |
| `raster.rs` | The rasteriser: spans, raster ops, clipping, polygons, anti-aliasing, strokes, arcs |
| `font.rs` | The core fonts: the XLFD list, matching, glyphs from the built-in faces |
| `render.rs` | RENDER, and HIDPI |
| `keymap.rs`, `colors.rs` | The keyboard map, and colour names |
| `control.rs`, `png.rs` | The stdin commands, and saving PNGs |
| `platform.rs` | Where the pointer is outside our windows, and the system's beep (macOS) |
| `fonts.sh`, `fonts/` | Cuts the built-in faces from DejaVu |

## Licence

MIT (`LICENSE`). The built-in DejaVu fonts have their own free licence
(`fonts/LICENSE`), and `src/rgb.txt` comes from X.Org under its MIT-style
licence.
