// delos-construct: a Hyprland plugin that builds a window instead of zooming it in.
//
// Hyprland's own ways of opening a window either stretch its picture (popin,
// gnomed), which reads as a zoom towards the viewer, or fly it in from a
// screen edge (slide). The show's screens do neither: a thing is built flat,
// in the order of what matters in it. So, with the compositor's window
// animations off (hypr/hyprland.lua), this plugin opens a window like this:
//
//   1. its border and the strip along its top stand at once, the strip being
//      where a window keeps its bar;
//   2. a moment later the rest unrolls from under that strip, down to the
//      window's foot, a bright line riding the edge as it goes.
//
// Nothing is scaled, moved or faded: the window is at its place and its size
// from its first frame, and all that changes is how much of it is let through.
// A window closes as the compositor is set to close it (at once).
//
// How: Hyprland lets a "transformer" be attached to a window. While one is
// attached the window is drawn through it, and the transformer may set the
// box its surfaces are clipped to. One is attached when a window opens and
// taken off when the window is all there.
//
// Built against the installed Hyprland headers (see the Makefile); a plugin
// must be rebuilt whenever Hyprland is updated, and Hyprland refuses to load
// one built for another version.

#include <algorithm>
#include <chrono>
#include <cstdlib>
#include <vector>

#include <hyprland/src/plugins/PluginAPI.hpp>
#include <hyprland/src/desktop/state/WindowState.hpp>
#include <hyprland/src/desktop/rule/windowRule/WindowRuleApplicator.hpp>
#include <hyprland/src/desktop/view/Window.hpp>
#include <hyprland/src/event/EventBus.hpp>
#include <hyprland/src/helpers/Color.hpp>
#include <hyprland/src/helpers/time/Time.hpp>
#include <hyprland/src/animation/AnimationManager.hpp>
#include <hyprland/src/output/Monitor.hpp>
#include <hyprland/src/render/Renderer.hpp>
#include <hyprland/src/render/pass/RectPassElement.hpp>
#include <hyprland/src/render/transformer/Transformer.hpp>

inline HANDLE PHANDLE = nullptr;

namespace {
    // Times are milliseconds, sizes logical pixels.
    constexpr float BAR_HIGH  = 34;  // the strip that stands first
    constexpr float HOLD_MS   = 24;  // how long it stands alone
    constexpr float UNROLL_MS = 110; // the rest, unrolled from under it
    constexpr float LINE_HIGH = 1;   // the bright line on the unrolling edge
    const CHyprColor LINE_COLOUR{0.659F, 1.0F, 0.957F, 1.0F}; // the palette's dl_aqua_hi
    const char*      CURVE = "settle";                        // from hypr/hyprland.lua: fast out of the gate, a short settle

    float                     g_slow = 1; // DELOS_CONSTRUCT_SLOW stretches the times, to study the motion
    CHyprSignalListener       g_onOpen, g_onRender;
    std::vector<PHLWINDOWREF> g_finished; // windows whose construction is over and still attached

    class CConstruction : public Render::IWindowTransformer {
      public:
        explicit CConstruction(PHLWINDOWREF window) : m_window(window), m_start(Time::steadyNow()) {}

        // The window's picture is left as it is: only its clip changes, before it is drawn.
        SP<Render::IFramebuffer> transform(SP<Render::IFramebuffer> in) override {
            return in;
        }

        void preWindowRender(CSurfacePassElement::SRenderData* data) override {
            const auto MONITOR = data->pMonitor.lock();
            const auto WINDOW  = m_window.lock();
            if (!MONITOR || !WINDOW || m_done)
                return;

            // Whatever happens below, the window is drawn again next frame. Nothing here is
            // put off to a later callback: one could outlive the plugin and run code that is gone.
            g_pHyprRenderer->damageWindow(WINDOW, true);

            const float SINCE = std::chrono::duration<float, std::milli>(Time::steadyNow() - m_start).count() / g_slow;
            const float BAR   = std::min<float>(BAR_HIGH, data->h);
            float       shown = BAR;
            if (SINCE >= HOLD_MS) {
                const float PART  = std::clamp((SINCE - HOLD_MS) / UNROLL_MS, 0.F, 1.F);
                const auto  BEZIER = Animation::mgr()->getBezier(CURVE);
                shown             = BAR + (data->h - BAR) * (BEZIER ? BEZIER->getYForPoint(PART) : PART);
            }

            if (SINCE >= HOLD_MS + UNROLL_MS) {
                // all there: it is taken off the window before the next frame is drawn (onFrame)
                m_done = true;
                g_finished.emplace_back(m_window);
                return;
            }

            // The clip is in the monitor's own pixels.
            CBox clip = {data->pos.x - MONITOR->m_position.x, data->pos.y - MONITOR->m_position.y, data->w, shown};
            clip.scale(MONITOR->m_scale).round();
            data->clipBox = clip;

            if (SINCE >= HOLD_MS) {
                CRectPassElement::SRectData line;
                const double                THICK = std::max(1.0, std::round(double{LINE_HIGH} * MONITOR->m_scale));
                line.box                          = {clip.x, clip.y + clip.h, clip.w, THICK}; // just under what is let through
                line.color                        = LINE_COLOUR;
                g_pHyprRenderer->addPassElement(makeUnique<CRectPassElement>(line));
            }
        }

        bool done() const {
            return m_done;
        }

      private:
        PHLWINDOWREF    m_window;
        Time::steady_tp m_start;
        bool            m_done = false;
    };

    // At the start of a frame, outside of any window's drawing: finished constructions come off.
    void onFrame(eRenderStage stage) {
        if (stage != RENDER_PRE || g_finished.empty())
            return;
        for (auto const& ref : g_finished) {
            if (const auto WINDOW = ref.lock())
                std::erase_if(WINDOW->m_transformers, [](const auto& t) {
                    const auto OURS = dynamic_cast<CConstruction*>(t.get());
                    return OURS && OURS->done();
                });
        }
        g_finished.clear();
    }

    void onOpen(PHLWINDOW window) {
        if (!window || window->m_X11DoesntWantBorders) // menus and tooltips of X11 programs
            return;
        if (window->m_ruleApplicator->noAnim().valueOrDefault())
            return;
        window->m_transformers.emplace_back(makeUnique<CConstruction>(PHLWINDOWREF{window}));
    }
}

// Do NOT change this function.
APICALL EXPORT std::string PLUGIN_API_VERSION() {
    return HYPRLAND_API_VERSION;
}

APICALL EXPORT PLUGIN_DESCRIPTION_INFO PLUGIN_INIT(HANDLE handle) {
    PHANDLE = handle;

    if (const char* SLOW = std::getenv("DELOS_CONSTRUCT_SLOW"); SLOW && std::atof(SLOW) >= 1)
        g_slow = std::atof(SLOW);

    g_onOpen   = Event::bus()->m_events.window.open.listen([](PHLWINDOW window) { onOpen(window); });
    g_onRender = Event::bus()->m_events.render.stage.listen([](eRenderStage stage) { onFrame(stage); });

    return {"delos-construct", "Builds a window instead of zooming it in: its top strip, then the rest unrolled", "neo-mittens", "0.1"};
}

APICALL EXPORT void PLUGIN_EXIT() {
    g_onOpen.reset();
    g_onRender.reset();
    g_finished.clear();
    // no window may keep code of ours once we are unloaded
    for (auto const& window : Desktop::windowState()->windows()) {
        if (window)
            std::erase_if(window->m_transformers, [](const auto& t) { return dynamic_cast<CConstruction*>(t.get()) != nullptr; });
    }
}
