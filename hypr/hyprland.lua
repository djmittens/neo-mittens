-- Hyprland config (Lua). Replaced hyprland.conf on 2026-10-20: Hyprland 0.56
-- deprecated the .conf format and 0.57 drops it.
-- Reference: https://wiki.hypr.land/Configuring/  API stubs: /usr/share/hypr/stubs/hl.meta.lua
--
-- Check before reloading:  Hyprland --verify-config -c ~/.config/hypr/hyprland.lua
--
-- hyprctl changed with the format: `hyprctl dispatch` now takes Lua
-- (hyprctl dispatch 'hl.dsp.focus({ workspace = 3 })') and `hyprctl keyword`
-- no longer works at all; use `hyprctl eval '<lua>'` instead.

-- Nvidia drivers
hl.env("LIBVA_DRIVER_NAME", "nvidia")
hl.env("__GLX_VENDOR_LIBRARY_NAME", "nvidia")
hl.env("ELECTRON_OZONE_PLATFORM_HINT", "auto")
hl.env("NVD_BACKEND", "direct")

hl.env("GRIMBLAST_EDITOR", "gimp")

hl.env("XCURSOR_THEME", "phinger-cursors-dark")
hl.env("XCURSOR_SIZE", "32")
hl.env("HYPRCURSOR_THEME", "phinger-cursors-dark")
hl.env("HYPRCURSOR_SIZE", "32")

-- Dynamic monitor detection - ultrawide monitor by EDID description, not
-- connector name. The DP connector index shifts around (DP-2 -> DP-5) after
-- driver reloads / replugs, which silently orphaned the monitor rule below and
-- left the panel at a 0x0 mode (i.e. dark). desc: follows the panel instead.
local ultrawide = "desc:Samsung Electric Company Odyssey G95NC"
local tv        = "desc:LG Electronics LG TV SSCR2"

hl.config({
    ecosystem = {
        no_update_news = false,
    },
})


------------------
---- MONITORS ----
------------------

-- Kept in a table so reapply_monitors() / nudge_hdr_monitors() below can
-- re-issue them at runtime (hypr-hdr-refresh calls those via hyprctl eval).
local monitors = {
    -- Catch-all FIRST so it can be overridden by the specific rules below. Any
    -- display that doesn't match a rule still gets a usable mode instead of 0x0.
    { output = "", mode = "preferred", position = "auto", scale = 1 },

    -- 120Hz:  mode = "7680x2160@120.00", sdrbrightness = 1.4
    -- HDR:    bitdepth = 10, cm = "hdredid", sdrbrightness = 1.4
    {
        output        = ultrawide,
        mode          = "7680x2160@240.00",
        position      = "0x0",
        scale         = 1,
        bitdepth      = 8,
        cm            = "srgb",
        sdrbrightness = 1.0,
        sdrsaturation = 1.0,
    },

    -- hdr not supported with hyprshade yet... so if i want low blue mode, it has to be for boths creens, and it looks like shit
    -- 3840x2160@119.88 is NOT a mode this TV advertises. (2026-09-21)
    -- ---------------------------------------------------------------
    -- Verified against `hyprctl monitors`: at 3840x2160 the EDID offers only
    -- 60.00 / 59.94 / 50.00 / 29.97 / 25.00 / 23.98. The only 120Hz modes on this
    -- panel are 2560x1440@120.00 and 1920x1080@119.88. So the old rule asking for
    -- 3840x2160@119.88 named a mode that does not exist, the rule was silently
    -- discarded, and the catch-all above took over — which is why the TV has
    -- been running 3840x2160@60 regardless of what this said.
    --
    -- If you want 4K120 here, it is a TV-side setting, not a Hyprland one: LG gates
    -- it behind the per-port "HDMI Deep Colour" / "HDMI ULTRA HD Deep Color" toggle
    -- for that specific input. Until that is on, the EDID will not expose 120Hz at
    -- 4K and no config here can conjure it.
    {
        output        = tv,
        mode          = "3840x2160@120.00",
        position      = "7680x0",
        -- 2 = couch-sized UI. Games still get real 4K, because of
        -- xwayland.force_zero_scaling below. Exception: PROTON_ENABLE_WAYLAND=1
        -- on GE-Proton10-34 sees 7680x4320 here; GE-Proton11-18 is fine.
        scale         = 2,
        bitdepth      = 10,
        cm            = "srgb",
        sdrbrightness = 1.8,
        sdrsaturation = 1.0,
    },
}

-- Show X11 apps (most Proton games) each monitor's real pixels. Without this a
-- game on the scaled TV is told the screen is 1920x1080.
hl.config({
    xwayland = {
        force_zero_scaling = true,
    },
})

for _, m in ipairs(monitors) do
    hl.monitor(m)
end

-- Global so `hyprctl eval 'reapply_monitors()'` can reach it.
function reapply_monitors()
    for _, m in ipairs(monitors) do
        hl.monitor(m)
    end
end

-- For any HDR monitor rule, flip to sRGB and back to force the panel to
-- re-init its colorimetry. hl.monitor() merges into the existing rule for that
-- output, so only `cm` changes.
function nudge_hdr_monitors()
    for _, m in ipairs(monitors) do
        if m.cm and m.cm:match("^hdr") then
            hl.monitor({ output = m.output, cm = "srgb" })
            hl.timer(function()
                hl.monitor({ output = m.output, cm = m.cm })
            end, { timeout = 200, type = "oneshot" })
        end
    end
end

hl.workspace_rule({ workspace = "1", monitor = ultrawide, default = true })
-- Workspace 3 is the game workspace (see gaming.lua). Pin it to the ultrawide
-- so it can't get created on the TV when no game is running.
hl.workspace_rule({ workspace = "3", monitor = ultrawide })


---------------------
---- MY PROGRAMS ----
---------------------

-- Kitty: GPU-accelerated, supports Kitty graphics protocol so TUIs like
-- bnetswitch can render real OW rank PNGs inline. Alacritty was the
-- previous default but doesn't support inline images at all.
--
-- Anything exec'd directly stays inside Hyprland's own systemd unit
-- (wayland-wm@Hyprland.service) and dies with it, including when systemd
-- stops the unit because the OOM killer hit a game in it. Long-lived apps
-- go through uwsm-app so each gets its own scope. Terminals go in app.slice
-- rather than uwsm's default app-graphical.slice, which uwsm tears down
-- with the session; outside it, the tmux server survives a compositor crash.
local terminal    = "uwsm-app -s app.slice -- ghostty"
local fileManager = "uwsm-app -- thunar"
-- The board: open windows, apps and actions as tiles (delos-shell/).
-- Pressing its key again closes it instead of opening a second one.
local menu        = "delos-board"
local emoji       = "~/.config/wofi/emoji.sh"


-------------------
---- AUTOSTART ----
-------------------

hl.env("XDG_CURRENT_DESKTOP", "Hyprland")
hl.env("XDG_SESSION_TYPE", "wayland")
hl.env("XDG_SESSION_DESKTOP", "Hyprland")

-- Equivalent of exec-once: fires once at startup, not on config reload.
hl.on("hyprland.start", function()
    hl.exec_cmd("dbus-update-activation-environment --systemd WAYLAND_DISPLAY XDG_CURRENT_DESKTOP HYPRLAND_INSTANCE_SIGNATURE")
    hl.exec_cmd("systemctl --user import-environment WAYLAND_DISPLAY XDG_CURRENT_DESKTOP")
    hl.exec_cmd("uwsm-app -- waybar")
    -- The volume popup and the Super+R board. Their keys would start them
    -- too; this keeps the first key press from being the slow one.
    hl.exec_cmd("uwsm-app -- volume-osd daemon")
    hl.exec_cmd("uwsm-app -- delos-board daemon")
    hl.exec_cmd("uwsm-app -s b -- swww-slideshow")
    -- Ghostty requires -e to run a command instead of parsing it as configuration.
    -- -A attaches to "main" if it survived a compositor restart, else creates it.
    hl.exec_cmd(terminal .. " -e /usr/bin/tmux new-session -A -s main", { workspace = "1" })
    hl.exec_cmd("uwsm-app -- firefox", { workspace = "1" })
end)


-------------------------------
---- ENVIRONMENT VARIABLES ----
-------------------------------

-- The config re-runs on every reload and hl.env() takes effect immediately,
-- so append only if missing or PATH grows on each reload.
local function path_append(dir)
    local path = os.getenv("PATH") or ""
    for entry in path:gmatch("[^:]+") do
        if entry == dir then
            return
        end
    end
    hl.env("PATH", path .. ":" .. dir)
end

local home = os.getenv("HOME")
path_append(home .. "/.local/bin")
path_append(home .. "/src/neo-mittens/powerplant")


-----------------------
---- LOOK AND FEEL ----
-----------------------

-- Delos: the desktop's theme (delos/palette.css). Lua cannot import that
-- stylesheet, so these are copies of its colours.
local delos = {
    aqua     = "52ddd3", -- line art, what is live
    aqua_hi  = "a8fff4", -- highlights
    line_dim = "1f4a4c", -- strokes of what is not live
}

hl.config({
    general = {
        gaps_in     = 0,
        gaps_out    = 0,
        border_size = 1,

        col = {
            -- A line is at full strength only where something is live.
            active_border   = { colors = { "rgba(" .. delos.aqua_hi .. "ff)", "rgba(" .. delos.aqua .. "ff)" }, angle = 45 },
            inactive_border = "rgba(" .. delos.line_dim .. "ff)",
        },

        -- Set to true enable resizing windows by clicking and dragging on borders and gaps
        resize_on_border = false,

        -- Please see https://wiki.hypr.land/Configuring/Extra/Tearing/ before you turn this on
        allow_tearing = false,

        layout = "dwindle",
    },

    decoration = {
        rounding       = 2,
        rounding_power = 2,

        -- Change transparency of focused and unfocused windows
        active_opacity   = 1.0,
        inactive_opacity = 1.0,

        -- The focused window glows; the others cast nothing.
        shadow = {
            enabled        = true,
            range          = 12,
            render_power   = 2,
            color          = "rgba(" .. delos.aqua .. "55)",
            color_inactive = "rgba(00000000)",
        },

        -- Lighter blur than default frosted-glass: just enough to soften
        -- the wallpaper behind kitty so text stays readable, without
        -- smearing the image into mush. Tune size/passes if too sharp:
        --   size 4 + passes 1 → soft veil
        --   size 6 + passes 2 → heavy frost
        blur = {
            enabled           = true,
            size              = 4,
            passes            = 1,
            new_optimizations = true,
            ignore_opacity    = true,
            xray              = false,

            vibrancy = 0.1696,
        },
    },

    -- NOTE on transparency mechanism:
    -- Kitty draws its background at 85% alpha (kitty.conf > background_opacity).
    -- Hyprland's window-level active_opacity (above) is 1.0 so it doesn't
    -- dim the per-pixel alpha kitty already drew. The blur block above
    -- blurs whatever is behind those transparent pixels (wallpaper or other
    -- windows) -- frosted-glass effect.
    --
    -- We don't need any windowrule for kitty: the default 1.0 active_opacity
    -- preserves kitty's own per-pixel alpha. If you want to force OTHER apps
    -- (e.g., wofi, slurp) to also be transparent, add per-class rules here.

    group = {
        groupbar = {
            enabled   = true,
            stacked   = false,
            font_size = 18,
        },
    },

    animations = {
        enabled = true,
    },
})

-- Delos motion (the delos repository: DESIGN.md, section 7; measured from
-- the show's own footage). There nothing scales up out of nowhere and no panel
-- fades in: a thing is built in two dimensions, in the order of what matters
-- in it, and it leaves faster than it came.
-- The compositor's own window styles cannot do that: popin and gnomed both
-- stretch the window's picture (a zoom), and slide flies it in from a screen
-- edge. So they are off, and a window simply appears and goes at once. The
-- construction is a plugin, hypr/plugins/delos-construct: with it loaded
-- (`hyprctl plugin load <path>/delos-construct.so`) a window's top strip
-- stands first and the rest unrolls from under it, by clipping, nothing
-- scaled. It is not loaded from here: a plugin has to be rebuilt for every
-- Hyprland update, and one loaded at login could keep the session from
-- starting. The notifications slide in from their screen edge; and what the
-- compositor calls a fade is a cut here: the two "cut" curves jump at one end.
-- Speeds are in DECISECONDS: 1.2 = 120 ms.
hl.curve("settle", { type = "bezier", points = { { 0.2, 0.8 }, { 0.3, 1 } } }) -- fast out of the gate, a short settle
hl.curve("cutIn",  { type = "bezier", points = { { 0, 1 },     { 0, 1 } } })   -- there from the first frame
hl.curve("cutOut", { type = "bezier", points = { { 1, 0 },     { 1, 0 } } })   -- there until the last frame
hl.curve("linear", { type = "bezier", points = { { 0, 0 },     { 1, 1 } } })
hl.curve("quick",  { type = "bezier", points = { { 0.15, 0 },  { 0.1, 1 } } })

hl.animation({ leaf = "global",        enabled = true, speed = 10,  bezier = "default" })
hl.animation({ leaf = "border",        enabled = true, speed = 1.2, bezier = "settle" })
hl.animation({ leaf = "windows",       enabled = true, speed = 1.4, bezier = "settle" })  -- moving and resizing
hl.animation({ leaf = "windowsIn",     enabled = false })
hl.animation({ leaf = "windowsOut",    enabled = false })
hl.animation({ leaf = "fadeIn",        enabled = false })
hl.animation({ leaf = "fadeOut",       enabled = false })
hl.animation({ leaf = "fade",          enabled = true, speed = 1.2, bezier = "settle" })
hl.animation({ leaf = "layers",        enabled = true, speed = 1.4, bezier = "settle" })
hl.animation({ leaf = "layersIn",      enabled = true, speed = 1.4, bezier = "settle", style = "slide" })
hl.animation({ leaf = "layersOut",     enabled = true, speed = 0.9, bezier = "linear", style = "slide" })
hl.animation({ leaf = "fadeLayersIn",  enabled = true, speed = 1.4, bezier = "cutIn" })
hl.animation({ leaf = "fadeLayersOut", enabled = true, speed = 0.9, bezier = "cutOut" })
-- Workspace switches are the mid-game "peek at Discord" path, so these are
-- tuned for snappiness over polish. Speeds are in DECISECONDS: 0.6 = 60ms.
-- Set enabled = false on any of these to disable the animation entirely.
-- Overwatch lives on normal workspace 3 (see gaming.lua), so the plain
-- `workspaces` timing matters just as much as the special one.
hl.animation({ leaf = "workspaces",       enabled = true, speed = 0.6, bezier = "quick", style = "fade" })
hl.animation({ leaf = "workspacesIn",     enabled = true, speed = 0.6, bezier = "quick", style = "fade" })
hl.animation({ leaf = "workspacesOut",    enabled = true, speed = 0.6, bezier = "quick", style = "fade" })
hl.animation({ leaf = "specialWorkspace", enabled = true, speed = 0.6, bezier = "quick", style = "fade" })

-- Workspace gaps written "vertical horizontal", like CSS's two-value shorthand.
local function gaps(vertical, horizontal)
    return { top = vertical, right = horizontal, bottom = vertical, left = horizontal }
end

-- "Smart gaps" / "No gaps when only" - force 16:9 centered on ultrawide only
-- For 7680x2160: 16:9 at full height = 3840x2160, centered with 1920px gaps on each side
hl.workspace_rule({ workspace = "w[tv1] m[desc:~Odyssey~]", gaps_out = gaps(0, 1920), gaps_in = 0 })
hl.workspace_rule({ workspace = "w[tv1] m[desc:~LG~]",      gaps_out = 0,             gaps_in = 0 })
hl.workspace_rule({ workspace = "f[1]",                     gaps_out = 0,             gaps_in = 0 })
hl.window_rule({ match = { float = false, workspace = "w[tv1]" }, border_size = 0, rounding = 0 })
hl.window_rule({ match = { float = false, workspace = "f[1]" },   border_size = 0, rounding = 0 })

-- --- Scratch Arena workspace rules ---
-- General scratch: 16:9 centered (3840x2160) with aesthetic breathing room
-- 60px top/bottom, 1940px left/right for 16:9
hl.workspace_rule({ workspace = "special:scratch", gaps_out = gaps(60, 1940), gaps_in = 16 })

-- Games arena: full monitor height, centered ultrawide column.
-- 0px top/bottom so games use all 2160px, 1320px left/right centers the
-- window (note: a 42px right-side bar is reserved, so usable width is
-- 7638 -> window lands at 4998x2160).
hl.workspace_rule({ workspace = "special:games", gaps_out = gaps(0, 1320), gaps_in = 12 })

-- --- Aesthetic rules for scratch arena windows ---
hl.window_rule({ match = { workspace = "special:scratch" }, border_size = 2 })
hl.window_rule({ match = { workspace = "special:games" },   border_size = 2 })

-- --- Auto-route game projects to games arena ---
-- Agent-launched games: match by title or class pattern
-- Add patterns here as your game projects emerge, e.g.:
-- hl.window_rule({ match = { class = "^(godot)$" },               workspace = "special:games silent" })
-- hl.window_rule({ match = { title = "^(Game Preview)" },         workspace = "special:games silent" })
-- hl.window_rule({ match = { class = "^(bevy_app|macroquad)$" },  workspace = "special:games silent" })
-- Tag-based: agents can launch with
--   hyprctl dispatch 'hl.dsp.exec_cmd("./my-game", { workspace = "special:games silent" })'
hl.window_rule({ match = { title = "^(Cataclysm)$" }, workspace = "special:games silent" })

hl.window_rule({ match = { title = "(1Password)" }, float = true, size = { 600, 600 }, center = true })

-- Blender popup/dialog windows (file browser, preferences, etc.)
hl.window_rule({ match = { class = "^(blender)$", float = true }, min_size = { 1200, 800 }, center = true })

-- Disable animation for slurp's selection layer; removes the black border
-- seen around screenshots. grimblast also adds this on each run.
hl.layer_rule({ match = { namespace = "^selection$" }, no_anim = true })

-- Delos glass: the bar, the launcher and the notifications are translucent
-- panels, frosted here. ignore_alpha keeps the blur off their cut corners.
for _, namespace in ipairs({ "waybar", "wofi", "notifications" }) do
    hl.layer_rule({ match = { namespace = "^" .. namespace .. "$" }, blur = true, ignore_alpha = 0.5 })
end

-- Delos things assemble instead of fading in: a wofi menu's rows flash in
-- one after another, the board (delos-shell/; its layer is "launcher")
-- unrolls from its top strip, and the volume popup (powerplant/volume-osd)
-- does likewise. They do that themselves,
-- so the compositor must not fade them as well. The frosted glass of those
-- two is not set above either: GTK 4 asks for that blur itself, and Hyprland
-- then ignores a `blur` rule for the surface.
for _, namespace in ipairs({ "wofi", "launcher", "volume-osd" }) do
    hl.layer_rule({ match = { namespace = "^" .. namespace .. "$" }, no_anim = true })
end

hl.config({
    dwindle = {
        preserve_split = true, -- You probably want this
        smart_split    = true, -- Split based on window dimensions
    },

    master = {
        new_status  = "master",
        orientation = "center",
    },

    binds = {
        -- Pressing a workspace bind while already on that workspace jumps back to
        -- the previous one. This is what makes `Mod+G` feel like the old
        -- `togglespecialworkspace` toggle now that the game lives on normal ws 3.
        -- NOTE: this is global -- it also affects Mod+1..Mod+9. Set to false if
        -- you'd rather have those be no-ops when already on the target workspace.
        workspace_back_and_forth = true,
    },

    misc = {
        force_default_wallpaper = -1,   -- Set to 0 or 1 to disable the anime mascot wallpapers
        disable_hyprland_logo   = true, -- If true disables the random hyprland logo / anime girl background. :(
        -- VRR: 0=off, 1=always, 2=fullscreen, 3=fullscreen_game.
        -- 3 enables adaptive sync ONLY for fullscreen windows that declare
        -- content type "game" (set by the `content` rule in gaming.lua).
        -- Desktop stays fixed-refresh, so no flicker on static content.
        -- This is a no-op for Overwatch whenever FPS exceeds 240 (VRR only acts
        -- below refresh rate); the win is stutter-free dips in heavier titles.
        vrr = 3,

        -- Input may turn displays ON. Nothing may turn them OFF. (2026-09-21)
        -- -------------------------------------------------------------------
        -- hypridle, swayidle, idlehack and wluma are all MASKED (symlinked to
        -- /dev/null in ~/.config/systemd/user), because their vendor presets are
        -- `enabled` and a package upgrade would otherwise silently start them again.
        -- Nothing in this system blanks the screen any more. The monitor is powered
        -- by hand, at its own button, on purpose.
        --
        -- These two only ever set DPMS *on*. They cannot blank anything, so they add
        -- no toggling; they are a one-way recovery net for the case where the panel
        -- is power-cycled and the compositor comes back believing DPMS is off, which
        -- would otherwise leave it dark with no daemon around to fix it. Requires no
        -- background process. Delete both lines if you want literally zero DPMS
        -- logic in the system.
        mouse_move_enables_dpms = true,
        key_press_enables_dpms  = true,
    },
})


---------------
---- INPUT ----
---------------

hl.config({
    input = {
        kb_layout    = "us",
        kb_variant   = "",
        kb_model     = "",
        kb_options   = "ctrl:nocaps",
        kb_rules     = "",
        repeat_rate  = 50,  -- repeats per second
        repeat_delay = 200, -- ms before repeat starts

        follow_mouse = 1,

        sensitivity = 0, -- -1.0 - 1.0, 0 means no modification.

        touchpad = {
            natural_scroll = false,
        },
    },
})

-- Example per-device config
hl.device({
    name        = "epic-mouse-v1",
    sensitivity = -0.5,
})


---------------------
---- KEYBINDINGS ----
---------------------

local mainMod = "SUPER" -- Sets "Windows" key as main modifier

local function bind(keys, dispatcher, opts)
    hl.bind(mainMod .. " + " .. keys, dispatcher, opts)
end

bind("Q",         hl.dsp.exec_cmd(terminal))
bind("C",         hl.dsp.window.close())
bind("SHIFT + C", hl.dsp.exec_cmd("hyprctl kill"))
bind("M",         hl.dsp.exit())
bind("E",         hl.dsp.exec_cmd(fileManager))
bind("V",         hl.dsp.window.float({ action = "toggle" }))
bind("T",         hl.dsp.group.toggle())
bind("R",         hl.dsp.exec_cmd(menu))
bind("period",    hl.dsp.exec_cmd(emoji))
bind("W",         hl.dsp.layout("togglesplit")) -- dwindle

-- Move focus with mainMod + arrow keys
bind("left",  hl.dsp.focus({ direction = "left" }))
bind("right", hl.dsp.focus({ direction = "right" }))
bind("up",    hl.dsp.focus({ direction = "up" }))
bind("down",  hl.dsp.focus({ direction = "down" }))

bind("H",         hl.dsp.exec_cmd("hypernav.py h"))
bind("J",         hl.dsp.exec_cmd("hypernav.py j"))
bind("K",         hl.dsp.exec_cmd("hypernav.py k"))
bind("L",         hl.dsp.exec_cmd("hypernav.py l"))
bind("P",         hl.dsp.exec_cmd("grimblast --notify copysave area"))
bind("SHIFT + P", hl.dsp.exec_cmd("grimblast --notify edit area"))

-- One-tap HDR fix: full reset + reapply + color nudge (absolute path)
bind("F12",         hl.dsp.exec_cmd("bash -lc '$HOME/src/neo-mittens/powerplant/hypr-hdr-refresh --hard --delay 3 --reapply --nudge-colors'"))
bind("SHIFT + F12", hl.dsp.exec_cmd("bash -lc '$HOME/src/neo-mittens/powerplant/hypr-hdr-refresh --safe --delay 3 --reapply --nudge-colors'"))

-- Fallback: force ultrawide to HDR with preferred mode
bind("F11", function()
    hl.monitor({ output = ultrawide, mode = "preferred", position = "0x0", scale = 1, bitdepth = 10, cm = "hdr" })
end)

-- Switch workspaces with mainMod + [0-9]
-- Move active window to a workspace with mainMod + SHIFT + [0-9]
for i = 1, 10 do
    local key = i % 10 -- 10 maps to key 0
    bind(tostring(key),             hl.dsp.focus({ workspace = i }))
    bind("SHIFT + " .. key,         hl.dsp.window.move({ workspace = i }))
end

-- Audio output switching (see powerplant/audio-switch).
-- Both also move already-playing streams to the new output.
-- Cycle Speakers -> TV -> Shokz (the FAVORITES list in the script; ones
-- that are off or disconnected are skipped).
bind("A",         hl.dsp.exec_cmd("audio-switch toggle"))
-- Full picker for everything else, same style as mainMod + R.
bind("SHIFT + A", hl.dsp.exec_cmd("audio-switch menu"))

-- ========================
-- SCRATCH ARENAS
-- ========================
-- Multiple named special workspaces, each with their own purpose and layout.
-- follow = false sends the window without switching focus (background send).

-- --- General Scratch (16:9 centered on ultrawide) ---
bind("S",         hl.dsp.workspace.toggle_special("scratch"))
bind("SHIFT + S", hl.dsp.window.move({ workspace = "special:scratch", follow = false }))

-- --- Game workspace (normal ws 3, required for direct scanout) ---
-- Overwatch lives on workspace 3, NOT special:games -- a special workspace
-- blocks direct scanout. With workspace_back_and_forth (see binds above),
-- pressing Mod+G again from ws3 returns you to where you came from, so this
-- still behaves like the old toggle.
bind("G",         hl.dsp.focus({ workspace = 3 }))
bind("SHIFT + G", hl.dsp.window.move({ workspace = 3, follow = false }))

-- --- Games Arena special workspace (Battle.net launcher, Cataclysm, etc) ---
-- Still useful as an overlay for launchers -- things you want to peek at and
-- dismiss, where scanout is irrelevant.
bind("B",         hl.dsp.workspace.toggle_special("games"))
bind("SHIFT + B", hl.dsp.window.move({ workspace = "special:games", follow = false }))

-- Scroll through existing workspaces with mainMod + scroll
bind("mouse_down", hl.dsp.focus({ workspace = "e+1" }))
bind("mouse_up",   hl.dsp.focus({ workspace = "e-1" }))

-- Move/resize windows with mainMod + LMB/RMB and dragging
bind("mouse:272", hl.dsp.window.drag(),   { mouse = true })
bind("mouse:273", hl.dsp.window.resize(), { mouse = true })

-- Laptop multimedia keys for volume and LCD brightness
-- The output volume keys also pop the meter (powerplant/volume-osd). wpctl
-- still does the work, so they keep working if the popup cannot run.
local function output_volume(wpctl_args)
    return hl.dsp.exec_cmd("wpctl " .. wpctl_args .. "; volume-osd show")
end
hl.bind("XF86AudioRaiseVolume",  output_volume("set-volume -l 1 @DEFAULT_AUDIO_SINK@ 5%+"),         { locked = true, repeating = true })
hl.bind("XF86AudioLowerVolume",  output_volume("set-volume @DEFAULT_AUDIO_SINK@ 5%-"),              { locked = true, repeating = true })
hl.bind("XF86AudioMute",         output_volume("set-mute @DEFAULT_AUDIO_SINK@ toggle"),             { locked = true, repeating = true })
hl.bind("XF86AudioMicMute",      hl.dsp.exec_cmd("wpctl set-mute @DEFAULT_AUDIO_SOURCE@ toggle"),   { locked = true, repeating = true })
hl.bind("XF86MonBrightnessUp",   hl.dsp.exec_cmd("brightnessctl s 10%+"),                           { locked = true, repeating = true })
hl.bind("XF86MonBrightnessDown", hl.dsp.exec_cmd("brightnessctl s 10%-"),                           { locked = true, repeating = true })

-- Requires playerctl
hl.bind("XF86AudioNext",  hl.dsp.exec_cmd("playerctl next"),       { locked = true })
hl.bind("XF86AudioPause", hl.dsp.exec_cmd("playerctl play-pause"), { locked = true })
hl.bind("XF86AudioPlay",  hl.dsp.exec_cmd("playerctl play-pause"), { locked = true })
hl.bind("XF86AudioPrev",  hl.dsp.exec_cmd("playerctl previous"),   { locked = true })


--------------------------------
---- WINDOWS AND WORKSPACES ----
--------------------------------

-- Ignore maximize requests from apps. You'll probably like this.
-- hl.window_rule({ match = { class = ".*" }, suppress_event = "maximize" })

-- Fix some dragging issues with XWayland
-- hl.window_rule({
--     match    = { class = "^$", title = "^$", xwayland = true, float = true, fullscreen = false, pin = false },
--     no_focus = true,
-- })


----------------
---- GAMING ----
----------------
-- Competitive low-latency gaming overrides (Overwatch, Battle.net).
-- Comment out the require to disable.
require("gaming")
