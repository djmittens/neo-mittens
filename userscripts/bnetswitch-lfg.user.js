// ==UserScript==
// @name         bnetswitch LFG bridge
// @namespace    https://github.com/xyzyx/neo-mittens
// @version      0.13.4
// @description  Overwatch LFG bridge and voice companion: avatars, speaker highlights, moderation shortcuts, and persistent voice history in bnetswitch.
// @match        https://discord.com/*
// @match        https://canary.discord.com/*
// @match        https://ptb.discord.com/*
// @grant        GM_xmlhttpRequest
// @grant        GM_setValue
// @grant        GM_getValue
// @grant        GM_log
// @grant        GM_addElement
// @grant        GM_setClipboard
// @grant        unsafeWindow
// @run-at       document-start
// @connect      127.0.0.1
// @connect      localhost
// @require      https://cdn.jsdelivr.net/npm/pako@2.1.0/dist/pako.min.js
// @updateURL    http://127.0.0.1:7172/bnetswitch-lfg.user.js
// @downloadURL  http://127.0.0.1:7172/bnetswitch-lfg.user.js
// ==/UserScript==
//
// =============================================================================
// ARCHITECTURE (v0.8.2)
// =============================================================================
//
// Discord's web client maintains a WebSocket gateway connection to
// gateway.discord.gg (and regional shards like gateway-us-east1-c.discord.gg)
// using compress=zlib-stream encoding. ALL state changes (messages, voice
// updates, channel edits, member joins, etc.) flow through that WebSocket
// as zlib-wrapped (78 da ...) deflate-compressed JSON. The encoder uses
// Z_SYNC_FLUSH between messages: each WS frame ends with bytes 00 00 ff ff.
//
// PIPELINE (page world):
//   1. At document-start we patch `window.WebSocket` constructor (PatchedWS)
//      AND `WebSocket.prototype.addEventListener`+`onmessage`. Both patches
//      are necessary because Discord's bundle may cache the original
//      WebSocket constructor before our @run-at document-start userscript
//      runs (race in Chromium MV3 + Tampermonkey).
//   2. Our PatchedWS does NOT modify the URL. Tried that in v0.8.0 -- it
//      breaks Discord because its bundle has its decompressor (eu.feed)
//      wired up to expect binary frames based on its own config, not the
//      URL. Stripping compress= triggers "Expected array buffer, but got
//      string" inside Discord, freezing the client on the splash screen.
//      So we let Discord see exactly what it expects, AND we tap the
//      compressed stream ourselves.
//   3. THE FIRST WS we observe is mid-stream -- our patches were a hair
//      too late. Its first bytes (e.g. dc bd ...) are mid-deflate-block,
//      not the zlib magic 78 da. Without the prior LZ77 dictionary we
//      can't decode it. We force-close that first WS once with code 4000.
//      Discord auto-reconnects (often to a regional shard) THROUGH our
//      PatchedWS this time, and our prototype patch attaches to onmessage
//      from the very first frame -- which begins with the zlib header
//      78 da, decoding cleanly thereafter.
//   4. Binary frames are forwarded via CustomEvent on `document` to the
//      userscript world (window.postMessage does NOT cross worlds in MV3
//      + TM, but DOM events do).
//
// PIPELINE (userscript world):
//   - DecompressionStream('deflate') (zlib-wrapped) maintains streaming
//     state per WS id. Each frame ends with the sync-flush marker
//     00 00 ff ff; after the marker we read the accumulated text as one
//     JSON object and dispatch to handleGatewayMessage(). Falls back to
//     'deflate-raw' on the first decompression error in case some Discord
//     deployments use raw deflate.
//   - Updates GW.channels + GW.voiceStates + GW.userVoiceChannel from
//     READY / GUILD_CREATE / VOICE_STATE_UPDATE.
//   - Filters MESSAGE_CREATE/UPDATE for LFG Tool embeds in
//     WATCHED_CHANNEL_IDS, parses author + description + voice channel
//     ID + URL, POSTs to bnetswitch.
//   - HTTP-polls /actions for join/nickname commands. Nickname changes
//     go through the REST API (PATCH /guilds/<id>/members/@me) using the
//     token we capture off Discord's own requests, with the old DOM walk
//     kept as a fallback; VC joins use gateway op 4 + pushState.
//
// =============================================================================

/* eslint-env browser, greasemonkey */
/* global GM_xmlhttpRequest, GM_setValue, GM_getValue, GM_log, GM_addElement, GM_setClipboard, unsafeWindow */

(function () {
  "use strict";

  // ============================================================================
  // Config
  // ============================================================================
  const BNETSWITCH_HOST = "http://127.0.0.1:7172";
  const BNETSWITCH_TOKEN = "bnetswitch-lfg-localhost-only-do-not-expose";
  const LFG_BOT_USERNAME = "LFG Tool";

  // Self-reported version. Match the @version metadata at the top of
  // this file. Exposed via bnetswitchLfgDiagnose so we can confirm
  // which build is actually loaded after a TM update or loader reload
  // (the @version banner is only visible in TM's UI).
  const USERSCRIPT_VERSION = "0.13.4";

  // Per-userscript-instance ID for multi-browser leader election.
  // bnetswitch elects the most-recently-registered tab as primary
  // and only delivers /actions to that one. Other tabs/browsers stay
  // active for ingestion + backfill but don't execute joins.
  const SESSION_ID = (() => {
    if (typeof crypto !== "undefined" && crypto.randomUUID) {
      return crypto.randomUUID();
    }
    return "sess-" + Date.now() + "-" + Math.random().toString(36).slice(2, 10);
  })();

  // Channel IDs to watch for LFG messages. Empty = watch every channel
  // (still filtered by author == LFG_BOT_USERNAME).
  const WATCHED_CHANNEL_IDS = [
    "182420486582435840", // #lfg-pc-na-ranked
  ];

  // ============================================================================
  // Logging
  // ============================================================================
  const log = (...args) => GM_log("[bnetswitch-lfg] " + args.map(String).join(" "));
  const warn = (...args) => log("WARN:", ...args);
  const debug = (...args) => {
    if (GM_getValue("debug", false)) log("DEBUG:", ...args);
  };

  const stats = {
    gateway_connections: 0,
    gateway_events: 0,
    lfg_posts_observed: 0,
    lfg_posts_forwarded: 0,
    voice_state_updates: 0,
    posts_attempted: 0,
    posts_succeeded: 0,
    posts_failed: 0,
  };

  // ============================================================================
  // Gateway state cache
  //
  // Updated by handleGatewayMessage() in response to Discord events.
  // Read by postLfgMessage() to enrich each LFG embed with VC info.
  // ============================================================================
  const GW = {
    // channel_id -> { name, type, user_limit, guild_id, parent_id }
    channels: new Map(),
    // channel_id -> Set<user_id>  (live voice membership)
    voiceStates: new Map(),
    // user_id -> channel_id  (reverse: which VC is each user in?)
    userVoiceChannel: new Map(),
    // guild_id -> { name }
    guilds: new Map(),
    // user_id -> { username, global_name, nick, tag, tag_enabled }
    //
    // `nick` is the per-server nickname (the name shown in the voice
    // channel); `tag` is Discord's <=4-char "server tag" from
    // primary_guild. Populated by ingestUser() from every gateway path
    // that carries a user object. Consumed by resolveMentions() and the
    // ctrl+click-to-copy feature.
    users: new Map(),
    // Server-specific identities must not be overwritten by another guild.
    members: new Map(),
    // Our own user id (from READY)
    meId: null,
    ready: false,
    discordSessionId: null,
  };

  // Every VOICE_STATE_UPDATE and member-list row in a 1M-member guild
  // carries a user, so GW.users / GW.members would grow for as long as the
  // tab stays open. Keep the most recently seen; Map order doubles as LRU.
  const IDENTITY_CACHE_LIMIT = 20000;
  function cacheIdentity(map, key, value) {
    map.delete(key);
    map.set(key, value);
    if (map.size > IDENTITY_CACHE_LIMIT) map.delete(map.keys().next().value);
  }

  // -------------------------------------------------------------------------
  // In-voice flag default-false safety timeout
  //
  // The loader uses unsafeWindow.__bnet_self_in_voice to gate
  // auto-reload. We set it true on VSU-for-self with channel_id, and
  // false on VSU-for-self with null channel_id OR at end of READY
  // when no self VSU was seen.
  //
  // BUT: when Discord auto-reconnects after our forced 4000-close
  // (needed to capture deflate-from-start), the NEW connection sends
  // RESUMED, not READY. The READY code path that flips undefined -> false
  // never runs. The flag stays undefined, and the loader's isInVoice()
  // defaults undefined to TRUE for safety -- meaning auto-reload is
  // permanently blocked even when the user isn't in voice at all.
  //
  // Fix: after the gateway has been alive for 12s and no VSU for
  // self has arrived, we're confidently NOT in voice (joining voice
  // generates a self VSU within ~1s; 12s is enough margin for slow
  // boot races). Flip undefined -> false then.
  // NOTE: we intentionally do NOT default __bnet_self_in_voice to false
  // on a timeout. The previous 12s timeout was causing mid-call reloads
  // when the gateway reconnect (forced 4000 close + RESUME) took longer
  // than 12s -- the flag defaulted to false, the loader saw "not in
  // voice", and reloaded the page, dropping the user from their call.
  //
  // Instead, we leave it `undefined` until an authoritative source sets
  // it: READY processing (line ~309), RESUMED processing (line ~356),
  // or a self-VSU event. The loader's isInVoice() treats `undefined` as
  // `true` (safe/don't-reload), which is the correct conservative default.

  // ============================================================================
  // HTTP helper (talks to bnetswitch on localhost)
  // ============================================================================
  // NOTE ON REQUEST COUNT
  //
  // Every call here creates a record in Tampermonkey's background page, and
  // TM does not reliably release completed ones. Memory cost therefore
  // scales with the NUMBER of calls, not their size. A 2s poll grew the
  // shared Firefox WebExtensions process to 8 GB in three days. Treat each
  // bnetRequest as expensive and prefer one long-lived request over many
  // short ones -- see the transport section near the bottom of this file.
  function bnetRequest(method, path, body = null, timeoutMs = 5000) {
    return new Promise((resolve, reject) => {
      GM_xmlhttpRequest({
        method,
        url: BNETSWITCH_HOST + path,
        headers: {
          "Content-Type": "application/json",
          Authorization: "Bearer " + BNETSWITCH_TOKEN,
          // Session ID for leader election. bnetswitch tracks the
          // most recently active session and only delivers /actions
          // to that one, so multi-browser doesn't race.
          "X-Bnet-Session": SESSION_ID,
        },
        data: body ? JSON.stringify(body) : null,
        onload: (resp) => {
          if (resp.status >= 200 && resp.status < 300) {
            try {
              resolve(resp.responseText ? JSON.parse(resp.responseText) : null);
            } catch (e) {
              resolve(resp.responseText);
            }
          } else {
            reject(new Error(`HTTP ${resp.status}: ${resp.responseText}`));
          }
        },
        onerror: (err) => reject(new Error(`network error: ${err && err.error}`)),
        ontimeout: () => reject(new Error("timeout")),
        timeout: timeoutMs,
      });
    });
  }

  // ============================================================================
  // Diagnostic function exposed on window for the user to call from console
  // ============================================================================
  (typeof unsafeWindow !== "undefined" ? unsafeWindow : window).bnetswitchLfgDiagnose =
    function () {
      console.log("=== bnetswitch-lfg gateway-tap diagnostic ===");
      console.log("userscript version:", USERSCRIPT_VERSION);
      console.log("stats:", stats);
      console.log("gateway ready:", GW.ready);
      console.log("known guilds:", GW.guilds.size);
      console.log("known channels:", GW.channels.size);
      console.log("cached users:", GW.users.size,
                  "(with server tag:",
                  Array.from(GW.users.values()).filter((u) => u.tag).length, ")");
      console.log("voice states tracked:", GW.voiceStates.size, "channels with users");
      let totalUsersInVoice = 0;
      for (const users of GW.voiceStates.values()) totalUsersInVoice += users.size;
      console.log("total users currently in voice:", totalUsersInVoice);
      console.log("watched channel IDs:", WATCHED_CHANNEL_IDS);
      console.log("subscribed guilds (op 14 sent):", subscribedGuilds.size,
                  Array.from(subscribedGuilds));
      console.log("tracked LFG VCs:", trackedVcs.size);
      // Per-tracked-VC visibility: do we have voice state for it?
      // This is the smoking gun for "0/5 when people are there" --
      // if the VC is tracked but voiceStates lacks an entry, op 14
      // didn't actually subscribe us to events for that VC's guild.
      console.log("\nTracked VC voice-state visibility:");
      for (const vcId of trackedVcs) {
        const ch = GW.channels.get(vcId);
        const hasState = GW.voiceStates.has(vcId);
        const count = hasState ? GW.voiceStates.get(vcId).size : "(no state)";
        console.log(`  ${vcId} ${ch?.name || "?"} guild=${ch?.guild_id || "?"} users=${count}`);
      }
      console.log("\nSample channels:");
      let i = 0;
      for (const [id, ch] of GW.channels) {
        if (i++ >= 5) break;
        console.log(`  ${id} ${ch.name} (type=${ch.type} limit=${ch.user_limit || "∞"})`);
      }
      // Return a structured object so the user can copy-paste it.
      return {
        version: USERSCRIPT_VERSION,
        stats: { ...stats },
        ready: GW.ready,
        meId: GW.meId,
        cached_users: GW.users.size,
        cached_users_with_tag: Array.from(GW.users.values()).filter((u) => u.tag).length,
        subscribedGuilds: Array.from(subscribedGuilds),
        trackedVcs: Array.from(trackedVcs).map((id) => {
          const ch = GW.channels.get(id);
          const stateSet = GW.voiceStates.get(id);
          return {
            id,
            name: ch?.name || null,
            guild_id: ch?.guild_id || null,
            user_limit: ch?.user_limit || null,
            users_in_state: stateSet ? stateSet.size : null,
            user_ids: stateSet ? Array.from(stateSet) : null,
          };
        }),
      };
    };

  // ============================================================================
  // Gateway message handler
  // ============================================================================

  function handleGatewayMessage(payload) {
    stats.gateway_events++;
    // op 0 = dispatch (most things). Other ops are heartbeat/identify/etc.
    if (payload.op !== 0) return;

    const t = payload.t;
    const d = payload.d;
    if (!d) return;

    // Diagnostic: count every event type we observe. Helps debug
    // missed/unhandled events when voice counts go stale.
    if (!stats.event_types) stats.event_types = {};
    stats.event_types[t] = (stats.event_types[t] || 0) + 1;

    switch (t) {
      case "READY":
        GW.discordSessionId = d.session_id || GW.discordSessionId;
        GW.meId = d.user?.id || null;
        if (d.user) ingestUser(d.user);
        for (const guild of d.guilds || []) {
          ingestGuild(guild);
        }
        GW.ready = true;
        // After READY, we know definitively whether we're in voice.
        // ingestGuild fans out voice_states through handleVoiceStateUpdate,
        // which sets __bnet_self_in_voice = true if our user_id appears.
        // If it's still undefined here, we are not in any voice channel.
        try {
          if (unsafeWindow.__bnet_self_in_voice === undefined) {
            unsafeWindow.__bnet_self_in_voice = false;
          }
        } catch (_) {}
        log(
          "gateway READY: meId=" +
            GW.meId +
            ", guilds=" +
            (d.guilds?.length || 0) +
            ", channels=" +
            GW.channels.size +
            ", inVoice=" +
            (unsafeWindow.__bnet_self_in_voice ? "yes" : "no")
        );
        // We DON'T blanket-subscribe to every guild's voice events on
        // READY anymore. For huge guilds (OW has 100k+ members) the
        // empty-channels op 14 subscribe is rejected -- Discord only
        // streams voice state when you specify which channels you
        // care about with member-range arrays.
        //
        // Instead, subscribeToGuildVoice gets called from
        // postLfgMessage (and from backfill, which also calls
        // postLfgMessage) with the specific VC channel ID. Each LFG
        // therefore upgrades the subscription with the channel
        // ranges Discord requires for voice state delivery.
        break;

      case "READY_SUPPLEMENTAL":
        // Has merged_members / merged_presences; not strictly needed for LFG.
        // Some voice states may live here too on recent Discord versions.
        for (const vs of d.merged_voice_states || []) {
          if (Array.isArray(vs)) {
            for (const v of vs) handleVoiceStateUpdate(v);
          } else {
            handleVoiceStateUpdate(vs);
          }
        }
        // merged_members is an array (per-guild) of arrays of member
        // objects; each member.user can carry a server tag. Cache them.
        for (const group of d.merged_members || []) {
          if (!Array.isArray(group)) continue;
          for (const member of group) {
            if (member && member.user) ingestUser(member.user, member.nick);
          }
        }
        break;

      case "RESUMED":
        recoverCurrentUser();
        // Discord just finished replaying events since our last
        // sequence number. Only an observed READY gives us a complete
        // initial voice snapshot. A resume-only tap cannot infer that an
        // absent self VSU means we're disconnected; keep the loader's
        // conservative unknown state until we recover identity/membership.
        try {
          if (GW.ready && unsafeWindow.__bnet_self_in_voice === undefined) {
            unsafeWindow.__bnet_self_in_voice = false;
            log("RESUMED with no self VSU -> in-voice = false");
          }
        } catch (_) {}
        break;

      case "GUILD_CREATE":
        ingestGuild(d);
        break;

      case "GUILD_MEMBER_UPDATE":
        ingestMember(d, d.guild_id);
        if (inMyVoiceChannel(d.user?.id)) scheduleRoster();
        break;

      case "GUILD_MEMBERS_CHUNK":
        for (const member of d.members || []) ingestMember(member, d.guild_id);
        if ((d.members || []).some((m) => inMyVoiceChannel(m.user?.id))) scheduleRoster();
        break;

      case "INTERACTION_SUCCESS":
        noteComponentOutcome(d, true);
        break;

      case "INTERACTION_FAILURE":
        noteComponentOutcome(d, false);
        break;

      case "CHANNEL_CREATE":
      case "CHANNEL_UPDATE":
        ingestChannel(d);
        break;

      case "CHANNEL_DELETE":
        // If this was a tracked LFG voice channel, the group
        // disbanded -- Discord auto-cleans empty VCs once the LFG
        // bot's lifecycle ends. Notify bnetswitch to drop any LFG
        // messages referencing this VC (otherwise the TUI shows a
        // stale "5/5" row for a VC that no longer exists).
        if (trackedVcs.has(d.id)) {
          trackedVcs.delete(d.id);
          GW.voiceStates.delete(d.id);
          bnetRequest("POST", "/voice/deleted", { channel_id: d.id })
            .catch((e) => debug("voice-deleted push failed:", e.message));
        }
        GW.channels.delete(d.id);
        GW.voiceStates.delete(d.id);
        for (const [userId, channelId] of GW.userVoiceChannel) {
          if (channelId === d.id) GW.userVoiceChannel.delete(userId);
        }
        // LFG VCs churn all session long; drop everything keyed by them.
        subscribedChannels.delete(`${d.guild_id}:${d.id}`);
        lastVoiceCount.delete(d.id);
        connectDenials.delete(d.id);
        voiceOwners.delete(d.id);
        scheduleRoster();
        break;

      case "VOICE_STATE_UPDATE":
        // Single-state form (legacy / smaller guilds).
        handleVoiceStateUpdate(d);
        break;

      case "VOICE_STATE_UPDATE_BATCH":
        // Modern Discord rolls multiple voice state changes into a
        // single batch event. WITHOUT THIS HANDLER VOICE COUNTS GO
        // STALE: post-READY voice events come exclusively as batches
        // for large guilds (OW), so the singular VOICE_STATE_UPDATE
        // never fires and our voiceStates Map drifts from reality.
        //
        // Empirically observed: 9 batch events / 30s in OW guild, 0
        // singular events. Without this dispatch, voice counts only
        // reflect READY_SUPPLEMENTAL's boot snapshot + any backfill
        // from GUILD_MEMBER_LIST_UPDATE.
        //
        // Format: { voice_states: [vs1, vs2, ...] } based on how
        // Discord serializes batched payloads. Fallback to other
        // shapes (just `d` being an array) defensively.
        {
          const batch = Array.isArray(d) ? d : (d.voice_states || []);
          for (const vs of batch) {
            if (vs && vs.user_id) handleVoiceStateUpdate({ ...vs, guild_id: vs.guild_id || d.guild_id });
          }
        }
        break;

      case "GUILD_MEMBER_LIST_UPDATE":
        // Response to op 14 lazy-guild requests with channel ranges.
        // Discord delivers the visible-member chunks here; some
        // members include a `voice_state` inline. Ingest those so we
        // pick up users who were already in the VC before we sent
        // op 14 (they don't generate VOICE_STATE_UPDATE events
        // because no state CHANGE happened from their perspective).
        //
        // Without this handler, voice counts under-count by however
        // many users joined the VC before our subscribe. After this,
        // op 14 doubles as a "fetch current voice state" call.
        if (d.ops && Array.isArray(d.ops)) {
          for (const op of d.ops) {
            const items = op.items || (op.item ? [op.item] : []);
            for (const it of items) {
              if (it && it.member && it.member.user) ingestMember(it.member, d.guild_id);
              if (it && it.member && it.member.voice_state) {
                const vs = it.member.voice_state;
                handleVoiceStateUpdate({
                  ...vs,
                  user_id: vs.user_id || it.member.user?.id,
                  guild_id: d.guild_id,
                });
              }
            }
          }
        }
        break;

      case "MESSAGE_CREATE":
      case "MESSAGE_UPDATE":
        noteInterfaceMessage(d);
        observeModerationMessage(d);
        // Authors and mentioned users carry user objects (+ nick via the
        // attached member, when present).
        if (d.author) ingestUser(d.author, d.member && d.member.nick);
        for (const u of d.mentions || []) ingestUser(u, u.member && u.member.nick);
        // Remember the newest message in the LFG channel for the Ctrl+G
        // jump hotkey (any author counts, not just the LFG bot).
        if (t === "MESSAGE_CREATE" && isWatchedChannel(d.channel_id)) {
          noteWatchedMessage(d.id);
        }
        if (shouldProcessLfgMessage(d)) {
          stats.lfg_posts_observed++;
          postLfgMessage(d);
        }
        break;

      case "MESSAGE_DELETE":
        interfaceMessages.delete(d.id);
        if (isWatchedChannel(d.channel_id)) {
          postLfgRemove(d.id);
        }
        break;

      case "MESSAGE_DELETE_BULK":
        for (const id of d.ids || []) interfaceMessages.delete(id);
        if (isWatchedChannel(d.channel_id)) {
          for (const id of d.ids || []) postLfgRemove(id);
        }
        break;
    }
  }

  function isWatchedChannel(channelId) {
    if (!channelId) return false;
    if (WATCHED_CHANNEL_IDS.length === 0) return true;
    return WATCHED_CHANNEL_IDS.includes(channelId);
  }

  function shouldProcessLfgMessage(msg) {
    if (!isWatchedChannel(msg.channel_id)) return false;
    if (!msg.author) return false;
    // Two cases match LFG Tool: bot username, or webhook author with that name
    const username = msg.author.username || msg.author.global_name;
    if (username !== LFG_BOT_USERNAME) return false;
    if (!msg.embeds || msg.embeds.length === 0) return false;
    return true;
  }

  function ingestGuild(guild) {
    if (!guild.id) return;
    GW.guilds.set(guild.id, { name: guild.name });

    for (const channel of guild.channels || []) {
      ingestChannel({ ...channel, guild_id: guild.id });
    }

    // Members shipped inline (small guilds) carry user objects + nicks.
    for (const member of guild.members || []) {
      if (member && member.user) ingestMember(member, guild.id);
    }

    // Voice states: each user currently in a VC of this guild.
    for (const vs of guild.voice_states || []) {
      handleVoiceStateUpdate({ ...vs, guild_id: guild.id });
    }
  }

  function ingestChannel(channel) {
    if (!channel.id) return;
    observeConnectDenials(channel);
    const previous = GW.channels.get(channel.id) || {};
    GW.channels.set(channel.id, {
      name: channel.name ?? previous.name ?? "",
      type: channel.type ?? previous.type,
      user_limit: channel.user_limit ?? previous.user_limit ?? 0,
      guild_id: channel.guild_id ?? previous.guild_id,
      parent_id: channel.parent_id !== undefined ? channel.parent_id : previous.parent_id || null,
    });
    if (!GW.meId || channel.id === GW.userVoiceChannel.get(GW.meId)) scheduleRoster();
  }

  /** Cache a user's identity, notably their "server tag".
   *
   * Discord's "server tag" is the <=4-char text in the user object's
   * `primary_guild.tag` (older payloads used `clan`). `identity_enabled`
   * is false when the user has a tag configured but isn't displaying it.
   *
   * Called from every gateway path that carries a full user object so the
   * ctrl+click-to-copy feature can resolve user_id -> tag without a REST
   * round-trip. We never clobber a previously-known tag with `undefined`:
   * many payloads (e.g. message authors) include the user object but omit
   * primary_guild, and we don't want those to erase a tag we already have.
   */
  function ingestUser(user, nick) {
    if (!user || !user.id) return;
    const prev = GW.users.get(user.id) || {};
    const pg = user.primary_guild || user.clan || null;
    let tag = prev.tag != null ? prev.tag : null;
    let tagEnabled = prev.tag_enabled;
    if (pg) {
      // primary_guild present and authoritative: trust it even to clear.
      tag = typeof pg.tag === "string" && pg.tag.length ? pg.tag : null;
      tagEnabled = pg.identity_enabled !== false && !!tag;
    }
    cacheIdentity(GW.users, user.id, {
      username: user.username || prev.username || null,
      global_name: user.global_name || prev.global_name || null,
      // Per-server nickname -- the name shown in the voice channel. Keep
      // the previous value when this payload doesn't carry a nick (many
      // user objects arrive without member context).
      nick: nick != null ? nick : prev.nick != null ? prev.nick : null,
      tag,
      tag_enabled: tagEnabled,
      avatar: user.avatar !== undefined ? user.avatar : prev.avatar,
    });
  }

  function ingestMember(member, guildId) {
    if (!member?.user?.id) return;
    ingestUser(member.user, member.nick);
    if (!guildId) return;
    const key = `${guildId}:${member.user.id}`;
    const previous = GW.members.get(key) || {};
    cacheIdentity(GW.members, key, {
      nick: member.nick !== undefined ? member.nick : previous.nick,
      avatar: member.avatar !== undefined ? member.avatar : previous.avatar,
    });
  }

  /** The name shown next to a user in a server/voice channel, following
   *  Discord's display priority: server nickname > global display name >
   *  username. Returns null if we have nothing cached. */
  function displayNameFor(userId) {
    const u = GW.users.get(userId);
    if (!u) return null;
    return u.nick || u.global_name || u.username || null;
  }

  function handleVoiceStateUpdate(vs) {
    if (!vs.user_id) return;
    stats.voice_state_updates++;

    // A resumed gateway may never replay CHANNEL_CREATE/GUILD_CREATE.
    // The voice event itself still tells us which guild owns this channel.
    if (vs.channel_id && vs.guild_id && !GW.channels.get(vs.channel_id)?.guild_id) {
      ingestChannel({ id: vs.channel_id, guild_id: vs.guild_id });
    }

    // Voice states embed the member (user + per-server nick) for the
    // person entering/leaving a VC. This is the richest source of names
    // for "people in voice channels" -- exactly the ctrl+click set.
    if (vs.member && vs.member.user) ingestMember(vs.member, vs.guild_id || GW.channels.get(vs.channel_id)?.guild_id);

    // Remove the user from their previous VC (if any)
    const prevChannelId = GW.userVoiceChannel.get(vs.user_id);
    if (prevChannelId) {
      const prev = GW.voiceStates.get(prevChannelId);
      if (prev) {
        prev.delete(vs.user_id);
        // KEEP the empty Set even when size hits 0. Deleting it
        // would erase the distinction between "VC is empty" (we know
        // it's empty) and "VC unknown" (we have no info). Downstream
        // count-pushers rely on `voiceStates.has(id)` to mean "we
        // KNOW the count of this VC" -- if true and size==0, it's
        // genuinely empty, push 0. If false, push null (unknown).
        //
        // Memory: empty Sets are tiny (~64 bytes), CHANNEL_DELETE
        // cleans them up when the LFG bot reaps the VC, so this
        // doesn't grow unbounded.
      }
    }

    // Add to the new VC (if any). channel_id is null when leaving voice.
    if (vs.channel_id) {
      if (!GW.voiceStates.has(vs.channel_id)) {
        GW.voiceStates.set(vs.channel_id, new Set());
      }
      GW.voiceStates.get(vs.channel_id).add(vs.user_id);
      GW.userVoiceChannel.set(vs.user_id, vs.channel_id);
    } else {
      GW.userVoiceChannel.delete(vs.user_id);
    }

    // Push the new VC count to bnetswitch in real-time so the LFG
    // view stays accurate as people join/leave. Filter to channels we
    // have outstanding LFG messages for, since most voice activity is
    // unrelated to LFG groups.
    if (prevChannelId && trackedVcs.has(prevChannelId)) {
      schedulePushVoiceCount(prevChannelId);
    }
    if (vs.channel_id && trackedVcs.has(vs.channel_id)) {
      schedulePushVoiceCount(vs.channel_id);
    }

    // Track whether WE are currently in a voice channel. The loader
    // userscript reads `unsafeWindow.__bnet_self_in_voice` to decide
    // whether it's safe to auto-reload the page after caching a new
    // userscript version. Reloading mid-call drops you from voice;
    // this flag prevents that.
    if (GW.meId && vs.user_id === GW.meId) {
      const inVoice = !!vs.channel_id;
      try { unsafeWindow.__bnet_self_in_voice = inVoice; } catch (_) {}
      if (inVoice) subscribeToGuildVoice(vs.guild_id || GW.channels.get(vs.channel_id)?.guild_id, vs.channel_id);
      if (!inVoice) {
        // We just left voice. If the loader has a pending update, this
        // is the moment to apply it.
        try {
          if (typeof unsafeWindow.__bnet_loader_notify_voice_left === "function") {
            unsafeWindow.__bnet_loader_notify_voice_left();
          }
        } catch (_) {}
      }
    }
    // Only our own channel feeds the roster. Rescheduling on every voice
    // change in a 1M-member guild kept pushRoster's DOM scans running
    // back-to-back for the whole call.
    const myChannel = GW.userVoiceChannel.get(GW.meId);
    if (!GW.meId || vs.user_id === GW.meId ||
        (myChannel && (prevChannelId === myChannel || vs.channel_id === myChannel))) {
      scheduleRoster();
    }
  }

  function inMyVoiceChannel(userId) {
    const mine = GW.userVoiceChannel.get(GW.meId);
    return !!mine && GW.userVoiceChannel.get(userId) === mine;
  }

  // Channels we've seen referenced in an LFG embed. Only push voice
  // updates for these to keep network traffic to a few /sec instead of
  // the whole guild's voice activity.
  const trackedVcs = new Set();

  // Newest message id seen in a watched (LFG) channel. Used by the Ctrl+G
  // hotkey to jump straight to the latest message. Updated from live
  // MESSAGE_CREATE events and from history backfill. Snowflakes are
  // time-ordered, so we keep the numerically-largest id.
  let latestWatchedMessageId = null;
  function noteWatchedMessage(id) {
    if (!id) return;
    try {
      if (!latestWatchedMessageId || BigInt(id) > BigInt(latestWatchedMessageId)) {
        latestWatchedMessageId = id;
      }
    } catch (_) {
      latestWatchedMessageId = id;
    }
  }

  // Guilds we've subscribed to via op 14 lazy request. We send the
  // subscribe once per guild on first sighting of an LFG embed in that
  // guild, then remember to avoid duplicate subscribes. Without the op
  // 14 subscription, Discord's gateway won't send VOICE_STATE_UPDATE
  // events for guilds the user isn't actively in voice in -- meaning
  // VC member counts never refresh after the initial post snapshot.
  const subscribedGuilds = new Set();
  // Tracks which (guild, channel) pairs we've already requested ranges
  // for. Discord scales op 14 subscriptions per channel; sending the
  // same channel twice is a no-op but burns bandwidth.
  const subscribedChannels = new Set(); // "guild_id:channel_id"
  // guild_id -> the VC we were sitting in when its last op 14 went out.
  const subscribedVoiceChannel = new Map();
  function subscribeToGuildVoice(guildId, vcChannelId) {
    if (!guildId) return;
    const channelKey = vcChannelId ? `${guildId}:${vcChannelId}` : null;
    let myChannel = GW.userVoiceChannel.get(GW.meId) || null;
    if (myChannel && GW.channels.get(myChannel)?.guild_id !== guildId) myChannel = null;
    const haveGuild = subscribedGuilds.has(guildId);
    const haveChannel = channelKey ? subscribedChannels.has(channelKey) : true;
    const voiceMoved = (subscribedVoiceChannel.get(guildId) || null) !== myChannel;
    if (haveGuild && haveChannel && !voiceMoved) return;
    subscribedGuilds.add(guildId);
    if (channelKey) subscribedChannels.add(channelKey);
    subscribedVoiceChannel.set(guildId, myChannel);
    // Build channels map: Discord large guilds (100k+ members like
    // the OW guild) require per-channel range subscriptions to start
    // streaming voice/presence events. Empty `channels: {}` returns
    // basic guild metadata but no voice state stream. Including the
    // specific LFG VC channel triggers GUILD_MEMBERS_CHUNK and
    // VOICE_STATE_UPDATE delivery for it.
    //
    // Range [[0, 99]] = top-100 members visible. Any positive range
    // works for our purposes -- we just need Discord to flag the
    // channel as "actively viewed" so voice events flow.
    //
    // An op 14 REPLACES the guild's channel ranges, so carry the VC we're
    // sitting in alongside the newest LFG channel -- and nothing else. An
    // earlier version re-sent every LFG VC seen this session (hundreds, most
    // already deleted). With that subscription live, each LFG MESSAGE_CREATE
    // was seen 11-36 times on the socket Discord's own client reads; after
    // Discord re-identified (dropping our subscription) it was seen once.
    const channels = {};
    if (vcChannelId) channels[vcChannelId] = [[0, 99]];
    if (myChannel) channels[myChannel] = [[0, 99]];
    try {
      document.dispatchEvent(
        new CustomEvent("__bnetswitch_subscribe_guild__", {
          detail: { guild_id: guildId, channels },
        })
      );
      log("subscribed to guild voice events:", guildId,
          vcChannelId ? `(vc ${vcChannelId})` : "(guild only)");
    } catch (e) {
      debug("guild subscribe dispatch failed:", e.message);
    }
  }

  // Coalesce rapid-fire VOICE_STATE_UPDATE events: in burst scenarios
  // (whole stack joining at once) we'd otherwise fire N requests for
  // the same channel with sequential counts. Debounce per-channel so
  // only the latest count is sent.
  const pendingVcPush = new Map(); // channel_id -> timeout handle
  function schedulePushVoiceCount(channelId) {
    if (pendingVcPush.has(channelId)) return;
    const handle = setTimeout(() => {
      pendingVcPush.delete(channelId);
      pushVoiceCount(channelId);
    }, 200);
    pendingVcPush.set(channelId, handle);
  }

  function pushVoiceCount(channelId) {
    // Three-way semantic for `users`:
    //   number  -> we KNOW the count (state map has an entry, even if
    //              empty after the keep-empty-Set fix)
    //   0       -> VC exists, currently empty
    //   null    -> we don't know yet (op 14 subscribe pending, or VC
    //              not in our channel cache at all)
    //
    // Without the keep-empty-Set behavior, "size 0 after last user
    // left" would be indistinguishable from "no info", and we'd
    // regress to confidently lying with 0/5.
    const ch = GW.channels.get(channelId);
    const stateSet = GW.voiceStates.get(channelId);
    let users;
    if (stateSet) {
      users = stateSet.size;          // known: 0+
    } else if (ch) {
      // VC exists in channel cache, no voice state entry. With the
      // empty-Set fix this implies "we never received a VSU for this
      // VC" (boot race, op 14 still pending). Don't lie -- send null.
      users = null;
    } else {
      // VC not in channel cache at all. Either deleted or we never
      // saw CHANNEL_CREATE for it. Definitely unknown.
      users = null;
    }
    const capacity = ch?.user_limit || null;
    // A gateway re-identify replays every voice state in the guild, which
    // used to re-push every tracked VC at once (25 requests in 1ms).
    const key = `${users}/${capacity}`;
    if (lastVoiceCount.get(channelId) === key) return;
    lastVoiceCount.delete(channelId);
    lastVoiceCount.set(channelId, key);
    while (lastVoiceCount.size > 1000) lastVoiceCount.delete(lastVoiceCount.keys().next().value);
    bnetRequest("POST", "/voice/state", {
      channel_id: channelId,
      users,
      capacity,
    }).catch((e) => {
      if (lastVoiceCount.get(channelId) === key) lastVoiceCount.delete(channelId);
      debug("voice-state push failed:", e.message);
    });
  }

  // What bnetswitch was last told, so repeats cost no GM request. Each GM
  // request leaves a record in Tampermonkey's background page (see
  // bnetRequest). Cleared when bnetswitch restarts with empty state.
  const lastVoiceCount = new Map(); // channel_id -> "users/capacity"
  const lastLfgPost = new Map();    // message_id -> JSON body

  // ============================================================================
  // LFG message extraction (from gateway JSON, not DOM)
  // ============================================================================

  function postLfgMessage(msg) {
    const embed = msg.embeds[0];
    if (!embed) return;

    // Voice Channel field uses Discord's <#channel_id> mention syntax
    let vcChannelId = null;
    if (embed.fields) {
      for (const f of embed.fields) {
        if (!f.name || !f.name.toLowerCase().includes("voice channel")) continue;
        const m = (f.value || "").match(/<#(\d+)>/);
        if (m) {
          vcChannelId = m[1];
          break;
        }
      }
    }

    // Cross-reference our channel cache for name + capacity.
    // Distinguish "0 users" (we have voice state, the VC is empty)
    // from "unknown" (no voice state yet -- lazy subscribe pending).
    // See pushVoiceCount for why null != 0 here.
    const vcChannel = vcChannelId ? GW.channels.get(vcChannelId) : null;

    // Zombie-VC detection: if the LFG references a VC that's NOT in
    // our channel cache, AND we've already received GUILD_CREATE for
    // the LFG's guild (so channel cache is fully populated), the VC
    // was deleted before we connected -- group disbanded already.
    // Tell bnetswitch to drop this message and skip forwarding.
    //
    // Without this check, REST-backfilled LFGs from before our
    // session started accumulate as ghost rows in the TUI, all
    // showing "?/?" with no rank info and no joinable VC.
    //
    // Guard with the GW.guilds.has check to avoid false positives
    // during the brief window between READY and the first
    // GUILD_CREATE -- otherwise EVERY backfill LFG would look like
    // a zombie before its guild data arrives.
    const lfgGuildIdEarly =
      msg.guild_id || GW.channels.get(msg.channel_id)?.guild_id;
    if (vcChannelId && !vcChannel && lfgGuildIdEarly && GW.guilds.has(lfgGuildIdEarly)) {
      debug("zombie LFG (VC", vcChannelId, "deleted), removing:", msg.id);
      stats.zombie_lfgs_dropped = (stats.zombie_lfgs_dropped || 0) + 1;
      bnetRequest("POST", "/voice/deleted", { channel_id: vcChannelId })
        .catch((e) => debug("zombie cleanup failed:", e.message));
      // Don't forward this LFG -- it's already dead.
      return;
    }

    let vcUsers = null;
    if (vcChannelId) {
      const stateSet = GW.voiceStates.get(vcChannelId);
      if (stateSet) {
        vcUsers = stateSet.size;     // known: 0+
      } else if (vcChannel) {
        vcUsers = null;              // exists, no state yet
      } else {
        vcUsers = null;              // unknown VC
      }
    }
    const vcCapacity = vcChannel?.user_limit || null;
    const vcName = vcChannel?.name || null;

    // Mark this VC as "tracked" so future VOICE_STATE_UPDATE events
    // push updated counts to bnetswitch in real time. Also push the
    // CURRENT count immediately, which fixes backfilled LFG entries
    // whose counts were captured at post-time and have since gone
    // stale. Safe to call repeatedly: bnetswitch idempotently writes
    // to all messages with this voice_channel_id.
    if (vcChannelId) {
      const isNewlyTracked = !trackedVcs.has(vcChannelId);
      trackedVcs.add(vcChannelId);
      // Only push when we have at least some gateway data (READY/
      // GUILD_CREATE has populated voiceStates). Otherwise we'd push
      // 0 for VCs we just haven't seen state for yet, briefly
      // overwriting the post-time snapshot with a false 0.
      if (isNewlyTracked && GW.voiceStates.has(vcChannelId)) {
        schedulePushVoiceCount(vcChannelId);
      }
    }

    // Subscribe to voice events for this guild if we haven't already.
    // The guild_id comes from either the message itself OR the channel
    // record. Without this subscription, Discord's gateway never sends
    // VOICE_STATE_UPDATE events for VCs in this guild (unless we're
    // currently in voice in this guild), and the counts above will
    // never refresh past their initial post-time snapshot.
    const lfgGuildId =
      msg.guild_id ||
      GW.channels.get(msg.channel_id)?.guild_id ||
      (vcChannel && vcChannel.guild_id);
    if (lfgGuildId) {
      // Pass the LFG's VC ID so the subscribe includes it in the
      // channels-with-ranges map. Without that, large guilds (OW has
      // 100k+ members) won't stream voice events -- just empty
      // metadata. With it, we get GUILD_MEMBERS_CHUNK + voice state
      // updates for that specific VC.
      subscribeToGuildVoice(lfgGuildId, vcChannelId);
    }

    // Join Voice button URL is in the message components (Discord's
    // structured interaction button format).
    let vcUrl = null;
    for (const row of msg.components || []) {
      for (const btn of row.components || []) {
        if (btn.label === "Join Voice" && btn.url) {
          vcUrl = btn.url;
          break;
        }
      }
      if (vcUrl) break;
    }

    // Build the wire-format payload bnetswitch expects. Field names match
    // bnetswitch/src/lfg.rs::LfgMessage exactly.
    const payload = {
      message_id: msg.id,
      channel_id: msg.channel_id,
      channel_name: GW.channels.get(msg.channel_id)?.name || "unknown",
      author: embed.author?.name || msg.author.username || "unknown",
      title: embed.author?.name || null,
      // Description: same mention-stripping treatment as field values.
      // Without this, raw `<:Silver:1272...>` and `<#chan_id>` markup
      // leaks through to the TUI and clutters the description line.
      description: resolveMentions(embed.description || null),
      fields: (embed.fields || []).map((f) => ({
        name: f.name || "",
        value: resolveMentions(f.value || ""),
      })),
      timestamp_ms: Date.parse(msg.edited_timestamp || msg.timestamp) || Date.now(),
      voice_channel_users: vcUsers,
      voice_channel_capacity: vcCapacity,
      voice_channel_id: vcChannelId,
      voice_channel_url: vcUrl,
      guild_id: msg.guild_id || null,
    };

    // MESSAGE_UPDATEs that touch nothing we forward, and gateway
    // redeliveries of the same event, would otherwise each cost a request.
    const body = JSON.stringify(payload);
    if (lastLfgPost.get(msg.id) === body) {
      stats.lfg_posts_deduped = (stats.lfg_posts_deduped || 0) + 1;
      return;
    }
    lastLfgPost.delete(msg.id);
    lastLfgPost.set(msg.id, body);
    while (lastLfgPost.size > 500) lastLfgPost.delete(lastLfgPost.keys().next().value);

    debug("posting LFG", payload.author, payload.description, vcUsers + "/" + vcCapacity);
    stats.posts_attempted++;
    bnetRequest("POST", "/lfg/message", payload)
      .then(() => {
        stats.posts_succeeded++;
        stats.lfg_posts_forwarded++;
      })
      .catch((e) => {
        stats.posts_failed++;
        if (lastLfgPost.get(msg.id) === body) lastLfgPost.delete(msg.id);
        warn("post /lfg/message failed:", e.message);
      });
  }

  function postLfgRemove(messageId) {
    lastLfgPost.delete(messageId);
    debug("posting LFG removal", messageId);
    bnetRequest("POST", "/lfg/remove", { message_id: messageId }).catch((e) =>
      warn("post /lfg/remove failed:", e.message)
    );
  }

  /** Strip / resolve Discord's mention syntax in embed strings.
   *
   * Discord embeds emit raw mention markup that's only meaningful with
   * a live mention-resolver (the React rendering pipeline). When we
   * forward strings to a plain TUI, the markup leaks through as
   * unreadable noise like `<:Silver:1272892588453658796>` or
   * `<#1501058773...>`. Convert each to a human-friendly form.
   *
   * Mention forms (per discord.com/developers/docs/reference#message-formatting):
   *   <#id>            -> channel name (or "#unknown" if not cached)
   *   <:name:id>       -> :name:        (custom emoji)
   *   <a:name:id>      -> :name:        (animated custom emoji)
   *   <@id> / <@!id>   -> @username (best-effort) else "@user"
   *   <@&id>           -> @rolename (best-effort) else "@role"
   *   <t:unix[:fmt]>   -> human time (we just keep the raw timestamp)
   */
  function resolveMentions(text) {
    if (!text) return text;
    let out = text;
    // <#channel_id> -- replace with channel name when cached, else
    // a stable short placeholder so the raw 18-digit ID doesn't blow
    // up column widths.
    out = out.replace(/<#(\d+)>/g, (match, id) => {
      const ch = GW.channels.get(id);
      return ch ? ch.name : "#unknown";
    });
    // <:name:id> and <a:name:id> -- collapse to :name:
    out = out.replace(/<a?:([A-Za-z0-9_]+):\d+>/g, ":$1:");
    // <@user_id> / <@!user_id>
    out = out.replace(/<@!?(\d+)>/g, (match, id) => {
      const u = GW.users && GW.users.get && GW.users.get(id);
      return u ? `@${u.username || u.global_name || "user"}` : "@user";
    });
    // <@&role_id>
    out = out.replace(/<@&(\d+)>/g, "@role");
    return out;
  }

  // ============================================================================
  // WebSocket patch via main-world script injection
  //
  // Why this is more complex than a direct `unsafeWindow.WebSocket = ...`
  // assignment:
  //
  //   - In Firefox, Tampermonkey runs scripts in a security sandbox that
  //     wraps `unsafeWindow`. Assigning to `unsafeWindow.WebSocket` does
  //     not actually replace what the PAGE sees as `window.WebSocket`.
  //   - In Chromium with Manifest V3 user-scripts mode, similar isolation
  //     applies. Even when our patch "works" via unsafeWindow, the page's
  //     bundle may have captured a reference to the original constructor
  //     before our script ran.
  //
  // Workaround that works in both: inject an actual <script> element into
  // the page. Its contents run in the page's main world with the same
  // privileges as Discord's own bundle. This is the same technique used
  // by BetterDiscord, Vencord, every Discord-modding userscript.
  //
  // The injected script bridges gateway events back to us via
  // window.postMessage, which crosses content-script boundaries cleanly
  // in every browser.
  // ============================================================================

  const BRIDGE_MSG_TYPE = "__bnetswitch_lfg_gw__";

  function injectGatewayTap() {
    // The code below runs in the page's main world (where Discord's
    // bundle lives). It MUST be self-contained -- no closures over our
    // userscript variables.
    //
    // CRITICAL CONTEXT FOR FUTURE ME:
    //   Despite Discord's [FAST CONNECT] log messages suggesting a
    //   SharedWorker is involved, in 2026's stable build the gateway
    //   WebSocket is just a plain main-thread `new WebSocket(...)`. The
    //   "fast connect" name refers to how Discord's bundle pre-fetches
    //   gateway URLs from /api/v9/gateway, not to cross-tab WS sharing.
    //   We verified empirically: 0 SharedWorkers, 0 BroadcastChannels.
    //
    //   The race we DO need to handle: with @run-at document-start under
    //   Chromium MV3 + Tampermonkey, our patches install AFTER Discord's
    //   bundle has already started fetching its main script. The first
    //   gateway WebSocket is created BEFORE our PatchedWS constructor is
    //   in place (Discord caches `WebSocket` early). Only the PROTOTYPE
    //   patches catch messages on that first WS, and we miss the very
    //   first compressed frames so we can't decode subsequent ones.
    //
    //   SOLUTION: force-close that first WS once. Discord auto-reconnects
    //   THROUGH our PatchedWS this time, which strips compress=zlib-stream
    //   from the URL. The new connection sends plain JSON text frames we
    //   can parse directly without decompression.
    const code = `
      (function() {
        if (window.__bnetswitch_patched) return;
        window.__bnetswitch_patched = true;

        const stats = {
          ws_ctor_calls: 0,
          ws_gateway_calls: 0,
          ws_gateway_messages: 0,
          wsproto_listeners_wrapped: 0,
          wsproto_messages: 0,
          wsproto_gateway_messages: 0,
          wsproto_gateway_urls: [],
          wsproto_string_msgs: 0,
          wsproto_arraybuffer_msgs: 0,
          wsproto_blob_msgs: 0,
          wsproto_json_parsed: 0,
          wsproto_parse_failed: 0,
        };
        window.__bnetswitch_ws_stats = stats;

        const BRIDGE_TYPE = ${JSON.stringify(BRIDGE_MSG_TYPE)};
        const BRIDGE_BINARY_TYPE = ${JSON.stringify(BRIDGE_MSG_TYPE + "_bin")};
        const BRIDGE_EVENT_NAME = '__bnetswitch_lfg_event__';

        // CRITICAL: In Chromium MV3 + Tampermonkey, page-world
        // window.postMessage does NOT propagate to userscript-world
        // window.addEventListener('message'). The two worlds have separate
        // message channels even though the window object appears shared.
        //
        // We use CustomEvent on document instead -- DOM events fire across
        // worlds reliably because the DOM is the shared substrate.
        function bridgeDispatch(detail) {
          document.dispatchEvent(new CustomEvent(BRIDGE_EVENT_NAME, { detail }));
        }

        function bridgeGatewayMessage(payload) {
          bridgeDispatch({
            __bnet_type: BRIDGE_TYPE,
            event: 'message',
            payload: payload,
          });
        }

        // Forward raw zlib-compressed binary frames to the userscript world,
        // where pako (loaded via @require) lives and can decode the
        // streaming context. Each WS instance gets a unique id so the
        // userscript can keep a per-WS pako.Inflate.
        //
        // CRITICAL: For Discord's compress=zlib-stream, the first WS we
        // see is mid-stream -- HELLO and earlier frames were consumed by
        // Discord's listener before our prototype patch wrapped it (race
        // at document-start with MV3 user-scripts injection). Without the
        // prior frames' content we can't build the LZ77 sliding window,
        // so deflate fails with "invalid distance too far back". Solution:
        // force-close the first WS once. Discord reconnects with a fresh
        // deflate stream; the new WS goes through our wrapper from frame
        // 1 and we can decode from there.
        let __bnet_next_ws_id = 1;
        let __bnet_did_force_reconnect = false;
        const __bnet_ws_ids = new WeakMap();
        function bridgeBinaryGateway(ws, ab) {
          let id = __bnet_ws_ids.get(ws);
          if (id == null) {
            id = __bnet_next_ws_id++;
            __bnet_ws_ids.set(ws, id);
            bridgeDispatch({
              __bnet_type: BRIDGE_BINARY_TYPE,
              event: 'open',
              wsId: id,
              url: ws.url,
              isFirstAfterReconnect: __bnet_did_force_reconnect,
            });

            // On the very first gateway WS we see, force a reconnect so
            // we catch the deflate stream from the start. Subsequent WSs
            // (after reconnect) we let through normally.
            if (!__bnet_did_force_reconnect) {
              __bnet_did_force_reconnect = true;
              const target = ws;
              // Slight delay so Discord finishes initial setup; close
              // outside the message handler to avoid reentrancy.
              setTimeout(() => {
                try {
                  if (target.readyState === 1) {
                    console.log('[bnetswitch-lfg-injected] forcing gateway reconnect to capture deflate stream from start');
                    // 4000-4999 are application-defined close codes;
                    // Discord treats them as resumable.
                    target.close(4000, 'bnet-reset');
                  }
                } catch (e) {
                  console.log('[bnetswitch-lfg-injected] force-close failed:', e.message);
                }
              }, 50);
            }
          }
          // CustomEvent details cross worlds via structured cloning. The
          // ArrayBuffer is cloned (not transferred) but cost is acceptable
          // for ~10 KB/s gateway traffic.
          bridgeDispatch({
            __bnet_type: BRIDGE_BINARY_TYPE,
            event: 'binary',
            wsId: id,
            buffer: ab,
          });
        }

        // Discord gateway messages have shape { op, d, t?, s? }.
        function looksLikeGatewayMessage(data) {
          if (!data || typeof data !== 'object') return false;
          if (typeof data.op !== 'number') return false;
          // Op 0 dispatches have t (event name) and s (sequence). Other
          // ops (heartbeat, hello, etc.) have op only. Both are valid
          // gateway frames.
          return true;
        }

        // Match both gateway.discord.gg and regional shards like
        // gateway-us-east1-c.discord.gg (used by Discord after RESUME).
        const GATEWAY_URL_RE = /gateway[a-z0-9-]*\.discord\.gg/i;

        // ====================================================================
        // PATCH 1: window.WebSocket
        // Catches direct gateway connections (rare with Fast Connect).
        // ====================================================================
        const Original = window.WebSocket;
        if (Original) {
          // CRITICAL: do NOT modify the gateway URL. Discord's bundle has
          // its decompressor (eu.feed) wired up based on its own config,
          // not based on the URL. If we strip compress=zlib-stream, Discord
          // still feeds incoming string frames into its zlib decoder which
          // throws "Expected array buffer, but got string", breaking the
          // gateway entirely. Pass the URL through unchanged; we'll
          // decompress the binary frames ourselves.
          function PatchedWS(url, protocols) {
            stats.ws_ctor_calls++;
            const isGateway = typeof url === 'string' && GATEWAY_URL_RE.test(url);
            if (isGateway) {
              stats.ws_gateway_calls++;
              console.log('[bnetswitch-lfg-injected] gateway connect (direct WS)', url);
            }
            const ws = protocols !== undefined
              ? new Original(url, protocols)
              : new Original(url);
            return ws;
          }
          PatchedWS.prototype = Original.prototype;
          ['CONNECTING', 'OPEN', 'CLOSING', 'CLOSED'].forEach((k) => {
            PatchedWS[k] = Original[k];
          });
          window.WebSocket = PatchedWS;
        }

        // ====================================================================
        // PATCH 1b: WebSocket.prototype.addEventListener + onmessage
        // Even if Discord cached the original WebSocket constructor before
        // our userscript ran (possible with @run-at document-start +
        // module preload), instances still use the prototype's methods to
        // attach listeners. This catches ALL WebSocket message events
        // regardless of whose constructor reference was used.
        // ====================================================================
        if (window.WebSocket) {
          const WSProto = WebSocket.prototype;
          const origWSSend = WSProto.send;
          WSProto.send = function(data) {
            try {
              if (GATEWAY_URL_RE.test(this.url || '') && typeof data === 'string') {
                const payload = JSON.parse(data);
                if (payload.op === 6 && payload.d?.session_id) window.__bnet_gateway_session_id = payload.d.session_id;
              }
            } catch (_) {}
            return origWSSend.call(this, data);
          };
          const origWSAdd = WSProto.addEventListener;
          const origWSOnMsgDesc = Object.getOwnPropertyDescriptor(WSProto, 'onmessage');

          function wrapWSListener(listener) {
            if (!listener) return listener;
            if (listener.__bnet_wsp_wrapped) return listener.__bnet_wsp_wrapped;
            const wrapped = function(event) {
              stats.wsproto_messages++;
              try {
                let isGw = false;
                try {
                  if (this.url && GATEWAY_URL_RE.test(this.url)) {
                    isGw = true;
                    if (!stats.wsproto_gateway_urls.includes(this.url)) {
                      stats.wsproto_gateway_urls.push(this.url);
                      console.log('[bnetswitch-lfg-injected] gateway WS via prototype patch:', this.url);
                    }
                  }
                } catch (e) {}
                if (isGw) {
                  stats.wsproto_gateway_messages++;
                  const d = event.data;
                  if (typeof d === 'string') {
                    stats.wsproto_string_msgs++;
                    try {
                      bridgeGatewayMessage(JSON.parse(d));
                      stats.wsproto_json_parsed++;
                    } catch (e) {
                      stats.wsproto_parse_failed++;
                    }
                  } else if (d instanceof ArrayBuffer) {
                    stats.wsproto_arraybuffer_msgs++;
                    // Forward to userscript world for pako-based streaming
                    // inflate (we don't have pako in page world).
                    try {
                      // Slice to a fresh AB so we can transfer ownership.
                      const copy = d.slice(0);
                      bridgeBinaryGateway(this, copy);
                    } catch (e) {
                      stats.wsproto_parse_failed++;
                    }
                  } else if (d instanceof Blob) {
                    stats.wsproto_blob_msgs++;
                    const ws = this;
                    d.arrayBuffer().then(ab => {
                      try { bridgeBinaryGateway(ws, ab); }
                      catch (e) { stats.wsproto_parse_failed++; }
                    }).catch(() => { stats.wsproto_parse_failed++; });
                  } else {
                    stats.wsproto_other_msgs++;
                  }
                }
              } catch (e) {}
              return listener.call(this, event);
            };
            listener.__bnet_wsp_wrapped = wrapped;
            return wrapped;
          }

          WSProto.addEventListener = function(type, listener, options) {
            if (type === 'message' && typeof listener === 'function') {
              stats.wsproto_listeners_wrapped++;
              // Capture latest gateway WS reference so we can send op 4
              // (Voice State Update) to auto-join voice channels later.
              if (this.url && GATEWAY_URL_RE.test(this.url)) {
                window.__bnet_gw_ws = this;
              }
              return origWSAdd.call(this, type, wrapWSListener(listener), options);
            }
            return origWSAdd.call(this, type, listener, options);
          };

          if (origWSOnMsgDesc && origWSOnMsgDesc.set) {
            Object.defineProperty(WSProto, 'onmessage', {
              configurable: true,
              enumerable: origWSOnMsgDesc.enumerable,
              get() { return origWSOnMsgDesc.get?.call(this); },
              set(handler) {
                if (typeof handler === 'function') {
                  stats.wsproto_listeners_wrapped++;
                  if (this.url && GATEWAY_URL_RE.test(this.url)) {
                    window.__bnet_gw_ws = this;
                  }
                  return origWSOnMsgDesc.set.call(this, wrapWSListener(handler));
                }
                return origWSOnMsgDesc.set.call(this, handler);
              },
            });
          }
        }

        // ====================================================================
        // Voice-state-update bridge: userscript world dispatches a custom
        // event with {guild_id, channel_id}; we send op 4 over the gateway
        // WS. This triggers the same server-side action as clicking the
        // blue channel-mention link in an LFG embed -- Discord's bundle
        // picks up the resulting VOICE_STATE_UPDATE and connects WebRTC,
        // so we end up actually joined to the VC. Beats pushState (which
        // only navigates without joining).
        // ====================================================================
        document.addEventListener('__bnetswitch_voice_state__', async function(event) {
          const detail = event.detail || {};
          // After suspension/reconnect the gateway WS reference may be
          // stale (closed) or not yet captured on the new connection.
          // Retry a few times to give Discord's reconnect flow time to
          // establish a new WS and for our capture hook to fire.
          const MAX_RETRIES = 10;
          const RETRY_MS = 300;
          let ws = null;
          for (let i = 0; i < MAX_RETRIES; i++) {
            ws = window.__bnet_gw_ws;
            if (ws && ws.readyState === 1) break;
            if (i < MAX_RETRIES - 1) {
              console.log('[bnetswitch-lfg-injected] voice-state-update: WS not ready (attempt ' + (i+1) + '/' + MAX_RETRIES + '), retrying in ' + RETRY_MS + 'ms');
              await new Promise(r => setTimeout(r, RETRY_MS));
            }
          }
          if (!ws) {
            console.log('[bnetswitch-lfg-injected] voice-state-update: no gateway WS captured after ' + MAX_RETRIES + ' attempts');
            return;
          }
          if (ws.readyState !== 1) {
            console.log('[bnetswitch-lfg-injected] voice-state-update: WS still not OPEN after ' + MAX_RETRIES + ' attempts (state=' + ws.readyState + ')');
            return;
          }
          try {
            const payload = JSON.stringify({
              op: 4,
              d: {
                guild_id: detail.guild_id || null,
                channel_id: detail.channel_id || null,
                self_mute: !!detail.self_mute,
                self_deaf: !!detail.self_deaf,
              },
            });
            ws.send(payload);
            console.log(
              '[bnetswitch-lfg-injected] sent op 4 voice state update',
              detail.guild_id, '->', detail.channel_id
            );
          } catch (e) {
            console.log('[bnetswitch-lfg-injected] voice state update send failed:', e.message);
          }
        });

        // ====================================================================
        // Lazy-guild subscription bridge (op 14):
        //
        // Discord gateway only emits VOICE_STATE_UPDATE for guilds the user
        // is engaged with: currently in voice OR has an explicit lazy-guild
        // subscription open. Without this, MESSAGE_CREATE events from the
        // LFG bot fine (channel-level subscribed via just being in the
        // guild), but VC-member-count changes never reach us. So
        // bnetswitch voice_channel_users counts freeze at post-time
        // snapshot.
        //
        // Web client uses the "Lazy Request" opcode 14 with activities:true
        // to receive voice/presence updates for a guild without joining a
        // voice channel. We dispatch this from userscript world via
        // CustomEvent; this page-world handler writes it to the gateway WS.
        // ====================================================================
        document.addEventListener('__bnetswitch_subscribe_guild__', function(event) {
          const detail = event.detail || {};
          const ws = window.__bnet_gw_ws;
          if (!ws) return;
          if (ws.readyState !== 1) return;
          if (!detail.guild_id) return;
          try {
            const payload = JSON.stringify({
              op: 14,
              d: {
                guild_id: detail.guild_id,
                typing: false,
                activities: true,
                threads: false,
                channels: detail.channels || {},
                members: detail.members || [],
              },
            });
            ws.send(payload);
            console.log(
              '[bnetswitch-lfg-injected] sent op 14 lazy guild subscribe for',
              detail.guild_id
            );
          } catch (e) {
            console.log('[bnetswitch-lfg-injected] guild subscribe failed:', e.message);
          }
        });

        // ====================================================================
        // Auth token capture: hook XMLHttpRequest.setRequestHeader and
        // window.fetch's headers init so we can intercept Discord's
        // bearer token. Used by the userscript-world backfill to query
        // /api/v9/channels/<id>/messages without re-authenticating.
        // ====================================================================
        const origSetHdr = XMLHttpRequest.prototype.setRequestHeader;
        XMLHttpRequest.prototype.setRequestHeader = function(name, value) {
          try {
            if (name && typeof name === 'string' && typeof value === 'string') {
              const ln = name.toLowerCase();
              if (ln === 'authorization' && value && window.__bnet_auth_token !== value) {
                window.__bnet_auth_token = value;
                document.dispatchEvent(new CustomEvent('__bnetswitch_auth_captured__', {
                  detail: { token: value, source: 'xhr' },
                }));
              }
              if (ln === 'x-super-properties') window.__bnet_super_props = value;
              if (ln === 'x-discord-locale') window.__bnet_locale = value;
            }
          } catch (e) {}
          return origSetHdr.call(this, name, value);
        };

        const origFetch = window.fetch;
        window.fetch = function(input, init) {
          try {
            if (String(input).includes('/interactions') && typeof init?.body === 'string') {
              const body = JSON.parse(init.body);
              if (body.session_id) window.__bnet_gateway_session_id = body.session_id;
            }
            if (init && init.headers) {
              const h = init.headers instanceof Headers
                ? init.headers
                : new Headers(init.headers || {});
              const auth = h.get('authorization');
              if (auth && window.__bnet_auth_token !== auth) {
                window.__bnet_auth_token = auth;
                document.dispatchEvent(new CustomEvent('__bnetswitch_auth_captured__', {
                  detail: { token: auth, source: 'fetch' },
                }));
              }
              const sp = h.get('x-super-properties');
              if (sp) window.__bnet_super_props = sp;
              const loc = h.get('x-discord-locale');
              if (loc) window.__bnet_locale = loc;
            }
          } catch (e) {}
          return origFetch.call(this, input, init);
        };

        // Hydrate from Discord's already-loaded client state. Gateway resume
        // replays changes, not every person who was in a VC before we tapped it.
        // Read cached exports only; never execute Discord module factories.
        let voiceStores = null;
        let storeDiscoveryAt = 0;
        let webpackRequire = null;
        function findVoiceStores(required = 'voice') {
          if (voiceStores?.[required]) return voiceStores;
          // Each pass walks every loaded module; a store still missing after
          // one is probably renamed, not late.
          if (Date.now() - storeDiscoveryAt < 30000) return voiceStores;
          storeDiscoveryAt = Date.now();
          if (!webpackRequire) {
            const chunks = window.webpackChunkdiscord_app;
            if (!chunks || typeof chunks.push !== 'function') return null;
            // webpack only runs the callback for an unseen chunk id and
            // records every id forever, so probe once and keep the require.
            const entry = [['bnetswitch-voice-' + Date.now()], {}, (r) => { webpackRequire = r; }];
            chunks.push(entry);
            if (chunks[chunks.length - 1] === entry) chunks.pop();
          }
          const req = webpackRequire;
          if (!req || !req.c) return null;
          const stores = voiceStores || {};
          for (const module of Object.values(req.c)) {
            let exports;
            try { exports = [module.exports, ...Object.values(module.exports || {})]; }
            catch (_) { continue; }
            for (const value of exports) {
              if (!value || typeof value !== 'object') continue;
              if (typeof value.getVoiceStatesForChannel === 'function') stores.voice = value;
              if (typeof value.getUser === 'function' && typeof value.getCurrentUser === 'function') stores.users = value;
              if (typeof value.getMember === 'function' && typeof value.getMembers === 'function') stores.members = value;
              if (typeof value.getChannel === 'function' && typeof value.getDMFromUserId === 'function') stores.channels = value;
              if (typeof value.getMessages === 'function' && typeof value.getMessage === 'function') stores.messages = value;
              if (typeof value.getSessionId === 'function') stores.session = value;
            }
          }
          if (stores.voice || stores.messages || stores.session) voiceStores = stores;
          return voiceStores;
        }
        document.addEventListener('__bnetswitch_voice_roster_request__', (event) => {
          const request = event.detail || {};
          try {
            const stores = findVoiceStores();
            if (!stores?.voice) throw new Error('Discord voice store unavailable; using rendered participant rows');
            const raw = stores.voice.getVoiceStatesForChannel(request.channel_id);
            if (!raw || typeof raw !== 'object') throw new Error('Discord voice store has no channel snapshot yet');
            const entries = raw instanceof Map ? [...raw.entries()] : Object.entries(raw);
            const states = [];
            for (const [key, state] of entries) {
              if (!state || typeof state !== 'object') continue;
              const id = state.userId || state.user_id || (Array.isArray(raw) ? null : key);
              const channelId = state.channelId || state.channel_id || request.channel_id;
              if (!id || channelId !== request.channel_id) continue;
              const user = stores.users?.getUser(id);
              const member = stores.members?.getMember(request.guild_id, id);
              states.push({ user_id: id, channel_id: channelId, guild_id: request.guild_id,
                member: { user: user ? { id, username: user.username, global_name: user.globalName || user.global_name, avatar: user.avatar } : { id },
                  ...(member && member.nick !== undefined ? { nick: member.nick } : {}),
                  ...(member && member.avatar !== undefined ? { avatar: member.avatar } : {}) } });
            }
            // Confirm the requested channel still contains self before using
            // its snapshot to remove stale members from the userscript cache.
            if (!states.some((s) => s.user_id === request.me_id)) throw new Error('Discord voice snapshot does not contain self yet');
            const channel = stores.channels?.getChannel(request.channel_id);
            document.dispatchEvent(new CustomEvent('__bnetswitch_voice_roster_snapshot__', {
              detail: JSON.stringify({ channel_id: request.channel_id, guild_id: request.guild_id,
                states, channel_name: channel?.name || null, source: 'discord_store' }),
            }));
          } catch (e) {
            document.dispatchEvent(new CustomEvent('__bnetswitch_voice_roster_snapshot__', {
              detail: JSON.stringify({ channel_id: request.channel_id, error: e.message }),
            }));
          }
        });

        document.addEventListener('__bnetswitch_interface_snapshot_request__', (event) => {
          try {
            const stores = findVoiceStores('messages');
            const collection = stores?.messages?.getMessages(event.detail?.channel_id);
            const messages = collection?.toArray?.() || collection?._array || (Array.isArray(collection) ? collection : []);
            const normalizeComponent = (c) => ({ type: c.type, custom_id: c.custom_id || c.customId, label: c.label,
              disabled: c.disabled, options: c.options, channel_types: c.channel_types || c.channelTypes,
              components: c.components?.map(normalizeComponent) });
            const result = messages.slice(-100).map((m) => ({ id: m.id, channel_id: m.channel_id || m.channelId || event.detail.channel_id,
              guild_id: m.guild_id || m.guildId || event.detail.guild_id, application_id: m.application_id || m.applicationId,
              author: m.author ? { id: m.author.id, bot: m.author.bot } : null,
              content: m.content, embeds: m.embeds, flags: m.flags,
              interaction: m.interaction, interaction_metadata: m.interaction_metadata || m.interactionMetadata,
              components: m.components?.map(normalizeComponent) }));
            const sessionId = window.__bnet_gateway_session_id || stores?.session?.getSessionId?.() || null;
            document.dispatchEvent(new CustomEvent('__bnetswitch_interface_snapshot__', {
              detail: JSON.stringify({ messages: result, session_id: sessionId }),
            }));
          } catch (_) {}
        });

        window.__bnetswitch_patched_at = Date.now();
        console.log(
          '[bnetswitch-lfg-injected] WS constructor + WS.prototype patched at',
          window.__bnetswitch_patched_at
        );
      })();
    `;

    // Use GM_addElement when available -- it bypasses Discord's strict
    // CSP because the userscript-manager extension adds the element
    // with privileged origin. Falls back to plain createElement which
    // works in any browser without strict CSP (and is what runs in our
    // playwright Chromium dev environment).
    if (typeof GM_addElement === "function") {
      try {
        GM_addElement("script", { textContent: code });
        return;
      } catch (e) {
        warn("GM_addElement failed, falling back to manual injection:", e.message);
      }
    }

    const s = document.createElement("script");
    s.textContent = code;
    s.setAttribute("data-injector", "bnetswitch-lfg");
    (document.head || document.documentElement).appendChild(s);
    s.remove();
  }

  // Run injection immediately at document-start, BEFORE Discord's bundle.
  injectGatewayTap();

  // ============================================================================
  // Monetization / ad removal
  //
  // Discord seeds paid surfaces through the client: a sponsored "Quest" bar
  // (a brand ad with a "Get Reward!" button) above the account panel, Nitro
  // and Shop tabs in the home sidebar, gift buttons in the chat box and
  // profile popouts, and Nitro upsells wedged into the emoji picker,
  // soundboard, and profile editor. None of that is wanted here, so we hide
  // the lot with a stylesheet injected at document-start.
  //
  // WHY CSS AND NOT JS: these are React subtrees Discord re-mounts on
  // navigation, quest rotation, and popout open/close. A JS sweep would have
  // to re-run on every re-render (ie a MutationObserver, which v0.8 removed
  // on purpose). A stylesheet applies to whatever exists at paint time, for
  // free, forever. document-start injection means the ad never flashes.
  //
  // SELECTOR STRATEGY, most durable first:
  //   1. `data-*` hooks     -- eg li[data-settings-sidebar-item="nitro_panel"].
  //                            Discord uses these for its own test/telemetry
  //                            wiring, so they survive restyles.
  //   2. `href` values      -- eg a[href="/quest-home"]. Routes change far
  //                            less often than markup.
  //   3. `aria-label` text  -- eg [aria-label="Send a gift"].
  //   4. class substrings   -- last resort. Discord ships hashed CSS-module
  //                            names (`questRewardTile_a1b2c3`), so we match
  //                            `*=` on the readable prefix, same convention
  //                            as VOICE_USER_SELECTOR below. We use `*=` and
  //                            not `^=` because these elements usually carry
  //                            several classes and the one we want is rarely
  //                            first.
  //
  // Several rules hide a WRAPPER via :has() rather than the ad itself, eg the
  // quest bar is a `questRewardTile` inside a `mask` box inside the panels
  // section. Hiding only the tile leaves the mask behind as an empty gap.
  //
  // SELECTORS DERIVED FROM: Disblock Origin ("Adblock for Discord", TheSunCat
  // and contributors) <https://codeberg.org/AllPurposeMat/Disblock-Origin>,
  // which tracks Discord's markup churn far more closely than we can. That
  // project declares no license, so we reference its selectors -- which are
  // factual observations about Discord's DOM -- rather than vendoring its
  // file. If a group below stops working, diff against upstream first.
  //
  // TO TURN A GROUP BACK ON: delete its name from PROMO_BLOCK_GROUPS.
  // TO DEBUG A GROUP: run bnetswitchQuestProbe() in the console; it reports
  // per-group match counts, so a group reporting 0 is one Discord renamed.
  // ============================================================================

  // TOKEN-PREFIX MATCHING (why `[class*="quest"]` is a bug):
  //
  // `class` is a space-separated list, and `*=` matches anywhere in the raw
  // attribute string -- including *inside* a token. So `[class*="quest" i]`
  // also matches `re|quest|`, and Discord ships plenty of real classes built
  // on "request" (friend requests, request buttons, join-request rows). Those
  // are live UI, and we were hiding them.
  //
  // The readable half of a hashed CSS-module name is always a token PREFIX
  // (`questRewardTile_a1b2c3`), never a free-floating substring, so match it
  // as one: the token either starts the attribute, or follows a space.
  function classPrefix(name) {
    return `:is([class^="${name}" i], [class*=" ${name}" i])`;
  }

  // Same idea for `data-*` values, which delimit words with - or _ rather
  // than spaces (`data-list-item-id="quests___123"`, `friends-request-...`).
  function dataPrefix(attr, name) {
    return (
      `:is([${attr}^="${name}" i],` +
      ` [${attr}*="-${name}" i],` +
      ` [${attr}*="_${name}" i])`
    );
  }

  // Groups enabled by default. Remove a name to stop hiding that surface.
  const PROMO_BLOCK_GROUPS = [
    "questPanel",
    "questsMisc",
    "homeTabs",
    "gifts",
    "settingsTabs",
    "upsells",
  ];

  const PROMO_RULES = {
    // The bar from the bottom-left user area -- the one this started with.
    questPanel: [
      // Wrapper first: the tile sits in a `mask` box that would otherwise
      // remain as an empty strip above the account panel.
      `section[class*="panels"] > [class*="mask"]:has(${classPrefix("questRewardTile")})`,
      `section[class*="panels"] ${classPrefix("questRewardTile")}`,
      // Scoped catch-all, in case the tile is renamed. Safe because it is
      // confined to the user-area panel and the channel sidebar; the real
      // Quests page renders in the main content area and is untouched.
      `section[aria-label="User area"] ${classPrefix("quest")}`,
      `section[class*="panels_" i] ${classPrefix("quest")}`,
      `[class*="sidebar_" i] ${classPrefix("quest")}`,
    ],

    // Quest surfaces sprinkled elsewhere in the client.
    questsMisc: [
      classPrefix("questBar"),
      classPrefix("questPromo"),
      dataPrefix("data-list-item-id", "quest"),
      dataPrefix("data-test-id", "quest"),
      // Quest icon on members-list rows.
      `div[class*="member__"] svg${classPrefix("questsIcon")}`,
      // Members-list quest popout (identified by its CDN image).
      'div[id*="popout_"]:has(div[class*="imgWrapper__"] img[src^="https://cdn.discordapp.com/quests"])',
      // Promoted quest cards in the "Active Now" friends sidebar.
      `div[class*="itemCard_"] > div div:has(div${classPrefix("questRewardTile")})`,
      // Completed-quest badge on profiles.
      'div[class*="tags"] div[role="group"] > a[href="https://discord.com/discovery/quests"]',
      // Quests block inside the gift inventory.
      'div[class*="container_"][style*="discovery/quest-mountain"]',
    ],

    // "Nitro" / "Shop" / "Quests" rows in the home (DM list) sidebar.
    // Hide the whole <li>, not the <a>, or an empty row is left behind.
    homeTabs: [
      'li[role="listitem"]:has(> div > a[href="/store"])',
      'li[role="listitem"]:has(> div > a[href="/shop"])',
      'li[role="listitem"]:has(> div > a[href="/quest-home"])',
      'li[role="listitem"]:has(a[href="/store"], a[href="/shop"], a[href="/quest-home"])',
    ],

    // Gift buttons: chat box, user header, DM profile sidebar, profile popout.
    gifts: [
      '[aria-label="Send a gift"]',
      '[class*="giftButton" i]',
      '[class*="profileButtons"] [aria-label*="gift" i]',
    ],

    // User Settings sidebar. NOTE: `billing_panel` is deliberately NOT hidden.
    // Hiding the page where you cancel a subscription is how you end up
    // paying for one you forgot about.
    settingsTabs: [
      'li[data-settings-sidebar-item="nitro_panel"]',
      'li[data-settings-sidebar-item="premium_guild_subscriptions_panel"]',
      'li[data-settings-sidebar-item="subscriptions_panel"]',
      'li[data-settings-sidebar-item="gift_panel"]',
    ],

    // Nitro upsells embedded in otherwise-useful UI. These hide only the
    // upsell chrome; the feature around it (emoji picker, soundboard,
    // profile editor) keeps working.
    upsells: [
      'aside[class*="upsellContainer"]',
      'div[class*="floatingNitroUpsell"]',
      'div[class*="premiumUpsell"]',
      'button[class*="premiumUpsell"]',
      'div[class*="upsellOverlayContainer"]',
      'div[class*="upsellBanner_"]',
      'div[class*="premiumFeatureBorder"]',
      'div[class*="premiumIconWrapper"]',
      // "your message is too long, get Nitro" nag under the character count.
      '[class*="characterCount"] > div[class*="upsell_"]',
      // "sneak peek" banner.
      'div[class*="notice"][class*="colorPremium"]',
      // Emoji picker: "Powered by Nitro" text, upsell rows, dividers.
      'div[class*="nitroTextAndBadge"]',
      'div[class*="tooltipPremiumContent"]',
      'div[class*="emojiPickerListWrapper"] div[class*="upsellContainer"]',
      'div[class*="nitroTopDividerContainer"]',
      'div[class*="nitroBottomDivider"]',
      'button[class*="shinyButton"]:has(div[class*="premiumSubscribeButton"])',
      // Profile editor "try it out" / guild profile upsells.
      'div[class*="tryItOutSection_"]',
      'div[class*="guildProfileUpsell_"]',
    ],
  };

  const PROMO_STYLE_ID = "bnet-no-promo-style";

  // Each group is emitted as its own rule block. CSS discards an ENTIRE rule
  // if any one selector in its comma list fails to parse, so grouping keeps a
  // future broken selector from taking every other rule down with it.
  function buildPromoCss() {
    const blocks = [];
    for (const group of PROMO_BLOCK_GROUPS) {
      const rules = PROMO_RULES[group];
      if (!rules) {
        warn("unknown promo block group:", group);
        continue;
      }
      blocks.push(`/* ${group} */\n${rules.join(",\n")} {\n  display: none !important;\n}\n`);
    }
    return blocks.join("\n");
  }

  function injectPromoBlockCss() {
    try {
      if (document.getElementById(PROMO_STYLE_ID)) return;
      const css = buildPromoCss();

      // GM_addElement bypasses Discord's strict CSP (see injectGatewayTap).
      // Pass an explicit parent: at document-start <head> may not exist yet,
      // and the default parent lookup would throw.
      if (typeof GM_addElement === "function") {
        try {
          GM_addElement(document.head || document.documentElement, "style", {
            id: PROMO_STYLE_ID,
            textContent: css,
          });
          return;
        } catch (e) {
          warn("GM_addElement(style) failed, falling back:", e && e.message);
        }
      }

      const style = document.createElement("style");
      style.id = PROMO_STYLE_ID;
      style.textContent = css;
      (document.head || document.documentElement).appendChild(style);
    } catch (err) {
      warn("promo css injection failed:", err && err.message);
    }
  }

  injectPromoBlockCss();
  // Re-assert once <head> exists, in case we ran before it was parsed and
  // Discord's bundle replaced documentElement's children.
  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", injectPromoBlockCss, { once: true });
  }

  // Console diagnostic: bnetswitchQuestProbe()
  //
  // Reports how many elements each group currently matches. A group at 0 is
  // either not on screen right now (settings tabs only exist while User
  // Settings is open) or renamed by Discord. `invalid` lists selectors this
  // browser refuses to parse, which is the other way a group silently dies.
  function questProbe() {
    const out = {
      styleInjected: !!document.getElementById(PROMO_STYLE_ID),
      enabled: PROMO_BLOCK_GROUPS.slice(),
      groups: {},
      invalid: [],
    };
    for (const [group, rules] of Object.entries(PROMO_RULES)) {
      let count = 0;
      const hits = [];
      for (const sel of rules) {
        let found;
        try {
          found = document.querySelectorAll(sel);
        } catch (err) {
          out.invalid.push({ group, selector: sel, error: err && err.message });
          continue;
        }
        if (found.length) {
          count += found.length;
          hits.push({ selector: sel, n: found.length });
        }
      }
      out.groups[group] = { matched: count, hits };
    }
    console.log("[bnetswitch-lfg] promo probe:", out);
    return out;
  }
  try {
    (typeof unsafeWindow !== "undefined" ? unsafeWindow : window).bnetswitchQuestProbe = questProbe;
  } catch (_) {}

  // ============================================================================
  // Cross-world event bridge (userscript world side)
  //
  // The page-world script forwards gateway events two ways:
  //   1. As parsed JSON objects (BRIDGE_MSG_TYPE) -- this is the common path
  //      because we force-reconnect the gateway at startup and our PatchedWS
  //      strips compress=zlib-stream from the URL, so Discord receives plain
  //      JSON text frames after that.
  //   2. As raw ArrayBuffer chunks (BRIDGE_BINARY_TYPE) -- backup for when
  //      our reconnect doesn't take effect (eg cached WebSocket constructor).
  //      Decoded here via DecompressionStream('deflate-raw').
  //
  // We use CustomEvent on document for cross-world IPC because in Chromium
  // MV3 + Tampermonkey, page-world window.postMessage does NOT propagate to
  // userscript-world window.addEventListener('message'). DOM events do.
  // ============================================================================
  const BRIDGE_BINARY_TYPE = BRIDGE_MSG_TYPE + "_bin";
  const BRIDGE_EVENT_NAME = "__bnetswitch_lfg_event__";
  const ZLIB_SUFFIX = [0x00, 0x00, 0xff, 0xff];
  const inflaters = new Map(); // wsId -> { writer, reader, buffer, ... }
  const decoder = new TextDecoder("utf-8");

  // Lightweight debug counters exposed via unsafeWindow so the dev can
  // probe pipeline health from the page-world (Playwright eval, devtools).
  const usw = typeof unsafeWindow !== "undefined" ? unsafeWindow : window;
  const usDebug = {
    pako_loaded: typeof pako !== "undefined",
    bridge_msg_received: 0,
    bridge_bin_received: 0,
    inflater_count: 0,
    inflate_finals: 0,
    inflate_json_ok: 0,
    inflate_pako_err: 0,
    last_pako_err: null,
    ws_first_frames: {},  // wsId -> first8 bytes hex
    ws_modes_tried: {},  // wsId -> { deflate, deflate-raw }
  };
  try { usw.__bnetswitch_us_debug = usDebug; } catch (e) {}

  function endsWithSyncMarker(u8) {
    const n = u8.length;
    if (n < 4) return false;
    return (
      u8[n - 4] === ZLIB_SUFFIX[0] &&
      u8[n - 3] === ZLIB_SUFFIX[1] &&
      u8[n - 2] === ZLIB_SUFFIX[2] &&
      u8[n - 1] === ZLIB_SUFFIX[3]
    );
  }

  // Pull complete top-level JSON objects out of an accumulated text
  // buffer, returning the parsed objects + any incomplete trailing
  // remainder (which the caller should keep for the next flush).
  // Multiple gateway messages can appear in our buffer between sync-
  // marker checks because the DecompressionStream reader is async and
  // may flush several frames worth of decoded text before we look.
  function extractJsonObjects(text) {
    const objects = [];
    let depth = 0;
    let start = -1;
    let inString = false;
    let escape = false;
    for (let i = 0; i < text.length; i++) {
      const c = text[i];
      if (escape) { escape = false; continue; }
      if (inString) {
        if (c === "\\") escape = true;
        else if (c === "\"") inString = false;
        continue;
      }
      if (c === "\"") { inString = true; continue; }
      if (c === "{") {
        if (depth === 0) start = i;
        depth++;
      } else if (c === "}") {
        depth--;
        if (depth === 0 && start >= 0) {
          objects.push(text.slice(start, i + 1));
          start = -1;
        }
      }
    }
    const remainder = depth > 0 && start >= 0 ? text.slice(start) : "";
    return { objects, remainder };
  }

  // Streaming inflate via native DecompressionStream. Discord's
  // compress=zlib-stream is supposed to be zlib-wrapped per protocol,
  // but in practice we've observed both formats on different connections.
  // We try both: 'deflate' (zlib-wrapped) first, fall back to 'deflate-raw'
  // on the FIRST decompression error.
  function makeInflater(wsId, format) {
    format = format || "deflate";
    let stream;
    try {
      stream = new DecompressionStream(format);
    } catch (e) {
      warn("DecompressionStream not supported for", format, ":", e.message);
      return null;
    }
    const state = {
      wsId,
      format,
      buffer: "",
      writer: stream.writable.getWriter(),
      reader: stream.readable.getReader(),
      tried_formats: [format],
    };
    (async () => {
      try {
        while (true) {
          const { value, done } = await state.reader.read();
          if (done) break;
          state.buffer += decoder.decode(value, { stream: true });
        }
      } catch (e) {
        // reader fail propagates from writer error. We retry in feedBinaryFrame.
      }
    })();
    return state;
  }

  function ensureInflater(wsId, format) {
    if (inflaters.has(wsId)) return inflaters.get(wsId);
    const state = makeInflater(wsId, format);
    if (!state) return null;
    inflaters.set(wsId, state);
    usDebug.inflater_count = inflaters.size;
    return state;
  }

  // Buffer per-WS frames so we can retry with a different format if the
  // first attempt fails. Limit to a small replay buffer to bound memory.
  const replay_buffers = new Map(); // wsId -> Uint8Array[]
  let currentWsId = null; // newest gateway socket the page tap reported

  async function feedBinaryFrame(wsId, ab) {
    const u8 = new Uint8Array(ab);
    const isFinal = endsWithSyncMarker(u8);

    // Capture first8 of the very first frame for diagnostic.
    if (!usDebug.ws_first_frames[wsId]) {
      const n = Math.min(8, u8.length);
      usDebug.ws_first_frames[wsId] = Array.from(u8.slice(0, n))
        .map(b => b.toString(16).padStart(2, "0")).join(" ");
    }

    // Late frames from a socket Discord already replaced would only
    // resurrect an inflater nobody will ever clean up.
    if (currentWsId !== null && wsId !== currentWsId) return;
    let state = ensureInflater(wsId);
    if (!state) return;

    // Stash for potential replay on format change. Only the opening frames
    // matter: once one decodes, the format is settled and the stash (which
    // holds READY, often megabytes) is dropped.
    if (!state.decoded) {
      if (!replay_buffers.has(wsId)) replay_buffers.set(wsId, []);
      const replay = replay_buffers.get(wsId);
      if (replay.length < 8) replay.push(u8);  // bounded
    }

    try {
      await state.writer.write(u8);
    } catch (e) {
      if (state.retired) return;
      usDebug.inflate_pako_err++;
      usDebug.last_pako_err = "[" + state.format + "] " + e.message;

      // Try the other format if we haven't already.
      const tried = new Set(state.tried_formats);
      const next = tried.has("deflate-raw") ? null : "deflate-raw";
      inflaters.delete(wsId);
      if (!next) {
        warn("inflate failed for both formats:", e.message);
        usDebug.inflater_count = inflaters.size;
        replay_buffers.delete(wsId);
        return;
      }
      warn("inflate failed for", state.format, "-- retrying with", next);
      const newState = makeInflater(wsId, next);
      if (!newState) {
        usDebug.inflater_count = inflaters.size;
        return;
      }
      newState.tried_formats = [...tried, next];
      inflaters.set(wsId, newState);
      usDebug.inflater_count = inflaters.size;
      // Replay buffered frames into the new inflater.
      for (const buf of replay_buffers.get(wsId) || []) {
        try { await newState.writer.write(buf); }
        catch (e2) {
          warn("replay also failed:", e2.message);
          inflaters.delete(wsId);
          usDebug.inflater_count = inflaters.size;
          return;
        }
      }
      state = newState;
    }

    if (isFinal) {
      // Give the reader's microtask a chance to flush.
      await new Promise((r) => setTimeout(r, 0));
      if (!state.buffer) return;
      const { objects, remainder } = extractJsonObjects(state.buffer);
      state.buffer = remainder;
      if (objects.length === 0) return;
      usDebug.inflate_finals++;
      for (const objText of objects) {
        try {
          const payload = JSON.parse(objText);
          usDebug.inflate_json_ok++;
          if (!state.decoded) {
            state.decoded = true;
            replay_buffers.delete(wsId);
          }
          handleGatewayMessage(payload);
        } catch (e) {
          warn("inflated JSON parse failed:", e.message, objText.slice(0, 100));
        }
      }
    }
  }

  document.addEventListener(BRIDGE_EVENT_NAME, (event) => {
    const data = event.detail;
    if (!data) return;

    if (data.__bnet_type === BRIDGE_MSG_TYPE) {
      usDebug.bridge_msg_received++;
      if (data.event === "connect") {
        stats.gateway_connections++;
        log("gateway tap intercepted connect:", data.url);
      } else if (data.event === "message") {
        try { handleGatewayMessage(data.payload); }
        catch (e) { warn("handleGatewayMessage threw:", e.message); }
      }
    } else if (data.__bnet_type === BRIDGE_BINARY_TYPE) {
      usDebug.bridge_bin_received++;
      if (data.event === "open") {
        log("gateway WS open (compressed):", data.wsId, data.url);
        // Discord runs one gateway socket at a time, and the page tap never
        // reports closes. Retire every earlier inflater here: each kept its
        // zlib window, a pending read and up to 8 replay frames forever.
        currentWsId = data.wsId;
        for (const state of inflaters.values()) {
          state.retired = true;
          state.writer.abort().catch(() => {});
        }
        inflaters.clear();
        replay_buffers.clear();
        usDebug.inflater_count = inflaters.size;
      } else if (data.event === "binary" && data.buffer) {
        try { feedBinaryFrame(data.wsId, data.buffer); }
        catch (e) { warn("feedBinaryFrame threw:", e.message); }
      }
    }
  });

  log("gateway tap injected; awaiting Discord bundle to create gateway WS");

  // ============================================================================
  // Action poller (still HTTP-based; bnetswitch posts actions for us)
  // ============================================================================

  async function executeAction(action) {
    log("executing action", action.id, action.type);
    try {
      switch (action.type) {
        case "join_by_message": {
          await joinByMessage(action);
          break;
        }
        case "set_nickname": {
          // PRIMARY: REST. Guild-agnostic and immune to client redesigns.
          try {
            await setServerNicknameViaApi(action.guild_id, action.nickname);
            break;
          } catch (apiErr) {
            warn(
              "nickname REST path failed, trying DOM fallback:",
              apiErr.message
            );
            // FALLBACK: drive the UI like a human. Only possible when the
            // tab is already viewing the target guild -- the popout we
            // click lives in that guild's header.
            const urlMatch = window.location.pathname.match(/^\/channels\/(\d+)/);
            const currentGuild = urlMatch ? urlMatch[1] : null;
            if (currentGuild !== action.guild_id) {
              throw new Error(
                `REST failed (${apiErr.message}) and DOM fallback needs the ` +
                  `guild in view (current=${currentGuild || "none"}, ` +
                  `wanted=${action.guild_id})`
              );
            }
            try {
              await setServerNickname(action.nickname);
            } catch (domErr) {
              throw new Error(
                `REST failed (${apiErr.message}); DOM fallback failed ` +
                  `(${domErr.message})`
              );
            }
          }
          break;
        }
        case "leave_voice": {
          const btn = document.querySelector('[aria-label="Disconnect"]');
          if (!btn) throw new Error("disconnect button not found (not in a VC?)");
          btn.click();
          break;
        }
        case "moderate_voice": {
          await moderateVoiceViaInterface(action);
          break;
        }
        default:
          throw new Error("unknown action type: " + action.type);
      }
      await bnetRequest("POST", "/actions/ack", { id: action.id, success: true });
    } catch (e) {
      warn("action failed:", action.id, e.message);
      await bnetRequest("POST", "/actions/ack", {
        id: action.id,
        success: false,
        error: e.message,
      }).catch(() => {});
    }
  }

  async function joinByMessage(action) {
    // PRIMARY: send op 4 (Voice State Update) over the gateway WS. This
    // is exactly what the LFG embed's blue channel-mention link does
    // when you click it -- Discord's bundle picks up the resulting
    // VOICE_STATE_UPDATE event, sets up WebRTC, and you're actually in
    // the call. Just navigating to the channel URL (pushState or anchor
    // click) only switches view; it doesn't auto-join.
    if (action.guild_id && action.voice_channel_id) {
      log("joining via gateway op 4 (voice state update):",
        action.guild_id, "->", action.voice_channel_id);
      document.dispatchEvent(new CustomEvent("__bnetswitch_voice_state__", {
        detail: {
          guild_id: action.guild_id,
          channel_id: action.voice_channel_id,
          self_mute: false,
          self_deaf: false,
        },
      }));
      // Also navigate so the user sees the call view in their tab.
      const path = action.voice_channel_url
        ? new URL(action.voice_channel_url).pathname
        : `/channels/${action.guild_id}/${action.voice_channel_id}`;
      window.history.pushState(null, "", path);
      window.dispatchEvent(new PopStateEvent("popstate"));
      return;
    }

    // Fallback (no guild + channel ids): just navigate to whatever URL
    // we have, won't auto-join but at least gets the user there.
    if (action.voice_channel_url) {
      const path = new URL(action.voice_channel_url).pathname;
      log("joining via captured URL (no guild_id, navigation only):", path);
      window.history.pushState(null, "", path);
      window.dispatchEvent(new PopStateEvent("popstate"));
      return;
    }

    throw new Error(
      "no guild_id + voice_channel_id in action -- can't send op 4"
    );
  }

  // Track bnetswitch's process boot id. A change means it restarted and its
  // in-memory state is wiped, so we must re-backfill the LFG channel
  // history. This used to be its own 30s poll of /health; the boot id now
  // rides along on the SSE "boot" event and on every long-poll response, so
  // it costs zero extra requests.
  let __bnet_last_boot_id = null;
  function noteBootId(boot) {
    if (!boot) return;
    const isFirstConnect = __bnet_last_boot_id === null;
    const isRestart = !isFirstConnect && boot !== __bnet_last_boot_id;
    __bnet_last_boot_id = boot;
    if (!isFirstConnect && !isRestart) return;
    // A fresh bnetswitch knows nothing we told the previous one.
    lastLfgPost.clear();
    lastVoiceCount.clear();
    log(
      isFirstConnect
        ? "connected to bnetswitch (boot_id=" + boot + "); scheduling backfill"
        : "bnetswitch restarted (boot_id changed); re-backfilling LFG history"
    );
    __bnet_backfilled_channels.clear();
    __bnet_backfill_in_progress = false;
    scheduleBackfill();
  }

  function noteSessionRole(res) {
    if (!res || typeof res.is_primary !== "boolean") return;
    const wasPrimary = window.__bnet_is_primary;
    window.__bnet_is_primary = res.is_primary;
    if (wasPrimary === window.__bnet_is_primary) return;
    log(
      "session " + SESSION_ID.slice(0, 8) +
        " is " + (res.is_primary ? "PRIMARY" : "secondary") +
        " (" + (res.session_count || 0) + " active)"
    );
  }

  /** Apply a `/actions/long` response: boot id, leader-election state and
   *  any queued actions. One round-trip carries what used to take three
   *  separate periodic requests (/actions, /health, /register). */
  async function applyServerSnapshot(res) {
    if (!res || typeof res !== "object") return;
    noteSessionRole(res);
    noteBootId(res.boot_id);
    if (!Array.isArray(res.actions)) return;
    for (const a of res.actions) await executeAction(a);
  }

  // ============================================================================
  // History backfill: fetch the last N messages from each watched channel
  // via Discord REST so the LFG view is populated immediately on startup
  // (the gateway tap is real-time-only and won't replay history).
  // Re-run on each fresh auth token capture to handle reconnects.
  // ============================================================================
  let __bnet_auth_token = null;
  let __bnet_backfill_in_progress = false;
  const __bnet_backfilled_channels = new Set();

  document.addEventListener("__bnetswitch_auth_captured__", (event) => {
    const token = event.detail?.token;
    if (!token) return;
    const fresh = token !== __bnet_auth_token;
    __bnet_auth_token = token;
    if (fresh) {
      log("captured Discord auth token (source=" + (event.detail.source || "?") + "); scheduling backfill");
      scheduleBackfill();
      recoverCurrentUser();
    }
  });

  function scheduleBackfill() {
    if (__bnet_backfill_in_progress) return;
    __bnet_backfill_in_progress = true;
    let attempts = 0;
    const tryBackfill = async () => {
      attempts++;
      if (attempts > 60) {
        warn("backfill: gave up after 60 attempts (gateway never ready?)");
        __bnet_backfill_in_progress = false;
        return;
      }
      // Wait for both auth token AND gateway to have populated the guild's
      // channel cache (text AND voice channels). WATCHED_CHANNEL_IDS being
      // known means the text channel exists, but voice channels referenced
      // by LFG embeds are separate IDs populated by GUILD_CREATE. We use
      // a heuristic: require at least 20 channels known (a healthy guild
      // has hundreds) to avoid backfilling before voice channel metadata
      // is available, which causes "#unknown" VC names and "?/?" capacity.
      const allKnown = WATCHED_CHANNEL_IDS.every((cid) => GW.channels.has(cid));
      const enoughChannels = GW.channels.size >= 20;
      if (!__bnet_auth_token || !allKnown || !enoughChannels) {
        setTimeout(tryBackfill, 1000);
        return;
      }
      try {
        await backfillRecentMessages();
      } catch (e) {
        warn("backfill failed:", e.message);
      } finally {
        __bnet_backfill_in_progress = false;
      }
    };
    tryBackfill();
  }

  async function backfillRecentMessages() {
    for (const channelId of WATCHED_CHANNEL_IDS) {
      if (__bnet_backfilled_channels.has(channelId)) {
        debug("backfill: skipping already-backfilled channel", channelId);
        continue;
      }
      const ch = GW.channels.get(channelId);
      if (!ch) {
        warn("backfill: no channel info for", channelId);
        continue;
      }
      try {
        const url = "/api/v9/channels/" + channelId + "/messages?limit=50";
        const res = await fetch(url, {
          method: "GET",
          headers: { authorization: __bnet_auth_token, accept: "*/*" },
          credentials: "include",
        });
        if (!res.ok) {
          warn("backfill fetch", channelId, "failed:", res.status);
          continue;
        }
        const messages = await res.json();
        // Replay oldest -> newest so LfgState's front-insert ends up
        // newest-at-front, matching the real-time gateway flow.
        messages.reverse();
        let lfgFound = 0;
        for (const msg of messages) {
          // Re-shape to gateway dispatch format and reuse the existing
          // shouldProcessLfgMessage + postLfgMessage pipeline.
          try {
            handleGatewayMessage({
              op: 0,
              t: "MESSAGE_CREATE",
              s: 0,
              d: { ...msg, guild_id: msg.guild_id || ch.guild_id },
            });
            const username = msg.author?.username || msg.author?.global_name;
            if (username === LFG_BOT_USERNAME && msg.embeds?.length) lfgFound++;
          } catch (e) {
            warn("backfill: failed to process message:", e.message);
          }
        }
        log("backfill", channelId, ":", messages.length, "msgs (", lfgFound, "LFG)");
        __bnet_backfilled_channels.add(channelId);
      } catch (e) {
        warn("backfill error for", channelId, ":", e.message);
      }
    }
  }

  // ============================================================================
  // Voice status reporting (read from gateway state, no DOM needed)
  // ============================================================================
  // Voice state changes a handful of times an hour at most, but this used to
  // POST an identical payload every 30s -- ~2.9k GM_xmlhttpRequests/day, all
  // retained by Tampermonkey. Send only on actual change, plus a slow
  // heartbeat so a freshly restarted bnetswitch still learns our state.
  const STATUS_HEARTBEAT_MS = 5 * 60 * 1000;
  let __bnet_last_status_json = null;
  let __bnet_last_status_at = 0;

  // Voice companion. Only the Overwatch guild is tracked, and only the
  // elected browser supplies the persisted roster. IDs remain strings.
  const VOICE_GUILD = "94882524378968064";
  const INTERFACE_CHANNEL = "1192075868609183754";
  const voiceOwners = new Map();
  const connectDenials = new Map();
  let rosterTimer = null;
  let voiceSelectedId = null;
  let voiceFlags = {};
  let lastVoiceChannel = null;
  let lastRosterJSON = "";
  let lastRosterSent = 0;
  let rosterInFlight = false;
  let rosterDirty = false;
  let voiceSidebar = null;
  let voicePadding = null;
  let voiceAppStyle = null;
  let sidebarChannelId = null;
  let voiceHistoryOpen = false;
  let voiceSocket = null;
  let voiceSocketRetryAt = 0;
  let lastRosterAttemptAt = 0;
  let voiceSocketLastAckAt = 0;
  let voiceHistoryEvents = null;
  let identityRecovery = null;
  let identityRetryAt = 0;
  let identityError = null;
  let lastHydrationAt = 0;
  let rosterHydration = { source: "gateway", count: 0, error: null };
  let hydrationChannel = null;
  const interfaceMessages = new Map();
  let interactionNonce = 0n;
  let moderationNotice = "";
  const componentOutcomes = new Map();

  function noteComponentOutcome(payload, success) {
    const outcome = componentOutcomes.get(String(payload.nonce));
    if (!outcome || outcome.success === false) return;
    outcome.success = success;
    if (!success) {
      outcome.error = `bot interaction failed${payload.reason_code != null ? ` (reason ${payload.reason_code})` : ""}`;
      showVoiceNotice(outcome.error);
      if (outcome.action) postVoiceEvidence({ event_id: `interaction_failure:${payload.nonce}`, kind: "moderation_failed",
        channel_id: outcome.action.channel_id, user_id: outcome.action.user_id || GW.meId, actor_id: GW.meId,
        evidence: `${outcome.action.operation} ${outcome.stage}: ${outcome.error}` });
    }
  }

  function noteInterfaceMessage(message) {
    const previous = interfaceMessages.get(message.id);
    if (!message.id || (message.channel_id || previous?.message.channel_id) !== INTERFACE_CHANNEL) return false;
    const merged = { ...previous?.message, ...message };
    const fingerprint = JSON.stringify(merged);
    if (fingerprint === previous?.fingerprint) return false;
    interfaceMessages.delete(message.id);
    interfaceMessages.set(message.id, { message: merged, fingerprint, observed_at: Date.now() });
    while (interfaceMessages.size > 200) interfaceMessages.delete(interfaceMessages.keys().next().value);
    return true;
  }

  function refreshInterfaceSnapshot() {
    document.dispatchEvent(new CustomEvent("__bnetswitch_interface_snapshot_request__", { detail: { channel_id: INTERFACE_CHANNEL, guild_id: VOICE_GUILD } }));
  }
  document.addEventListener("__bnetswitch_interface_snapshot__", (event) => {
    try {
      const snapshot = JSON.parse(event.detail);
      if (snapshot.session_id) GW.discordSessionId = snapshot.session_id;
      for (const message of snapshot.messages || []) {
        if (noteInterfaceMessage(message)) observeModerationMessage(message);
      }
    } catch (e) { debug("interface snapshot:", e.message); }
  });

  function applyVoiceRoster(snapshot) {
    const currentChannel = GW.userVoiceChannel.get(GW.meId);
    if (!snapshot.channel_id || snapshot.channel_id !== currentChannel) return;
    if (snapshot.error) { rosterHydration.error = snapshot.error; return; }
    if (!Array.isArray(snapshot.states) || !snapshot.states.some((s) => s.user_id === GW.meId)) return;
    const ids = new Set(snapshot.states.map((s) => s.user_id));
    for (const id of [...(GW.voiceStates.get(currentChannel) || [])]) {
      if (!ids.has(id)) handleVoiceStateUpdate({ user_id: id, channel_id: null });
    }
    if (snapshot.channel_name) ingestChannel({ id: currentChannel, name: snapshot.channel_name, guild_id: VOICE_GUILD });
    for (const state of snapshot.states) handleVoiceStateUpdate(state);
    rosterHydration = { source: snapshot.source, count: ids.size, error: null };
    scheduleRoster();
  }

  document.addEventListener("__bnetswitch_voice_roster_snapshot__", (event) => {
    try { applyVoiceRoster(typeof event.detail === "string" ? JSON.parse(event.detail) : event.detail); }
    catch (e) { debug("voice roster hydration:", e.message); }
  });

  function hydrateRenderedVoice(channelId) {
    // Rendered rows are a partial snapshot: merge them, but don't interpret
    // scrolling/collapsing a row as someone leaving voice.
    let count = 0;
    for (const row of document.querySelectorAll(`[data-list-item-id^="voiceuser-${channelId}-"], [data-list-item-id^="voiceuser_${channelId}_"]`)) {
      if (row.closest("#bnetswitch-voice")) continue;
      const id = extractUserIdFromRow(row);
      if (!id) continue;
      count++;
      const name = row.querySelector('[class*="username"], [class*="name"]')?.textContent?.trim();
      const avatar = row.querySelector('img[src*="/avatars/"], image[href*="/avatars/"]');
      const avatarUrl = (avatar?.getAttribute("src") || avatar?.getAttribute("href"))?.replace(/\.(?:webp|gif)(?=\?|$)/, ".png");
      if (name) ingestMember({ user: { id }, nick: name }, VOICE_GUILD);
      if (avatarUrl) {
        const key = `${VOICE_GUILD}:${id}`;
        cacheIdentity(GW.members, key, { ...(GW.members.get(key) || {}), rendered_avatar_url: avatarUrl });
      }
      if (GW.userVoiceChannel.get(id) !== channelId) handleVoiceStateUpdate({ user_id: id, channel_id: channelId, guild_id: VOICE_GUILD });
    }
    if (count && rosterHydration.source !== "discord_store") rosterHydration = { ...rosterHydration, source: "rendered_rows", count };
  }

  function hydrateVoiceRoster() {
    const channelId = GW.userVoiceChannel.get(GW.meId);
    if (!channelId || GW.channels.get(channelId)?.guild_id !== VOICE_GUILD) return;
    if (hydrationChannel !== channelId) {
      hydrationChannel = channelId; lastHydrationAt = 0;
      rosterHydration = { source: "gateway", count: 0, error: null };
    }
    hydrateRenderedVoice(channelId);
    if (Date.now() - lastHydrationAt < 5000) return;
    lastHydrationAt = Date.now();
    document.dispatchEvent(new CustomEvent("__bnetswitch_voice_roster_request__", {
      detail: { channel_id: channelId, guild_id: VOICE_GUILD, me_id: GW.meId },
    }));
  }

  async function recoverCurrentUser() {
    if (GW.meId) return GW.meId;
    if (identityRecovery) return identityRecovery;
    if (Date.now() < identityRetryAt) return null;
    const token = getAuthToken();
    if (!token) { identityError = "Waiting for Discord identity/auth capture"; return null; }
    identityRetryAt = Date.now() + 15000;
    identityRecovery = (async () => {
      try {
        const response = await fetch("/api/v9/users/@me", {
          headers: { authorization: token, accept: "*/*" }, credentials: "include",
        });
        if (!response.ok) throw new Error(`current-user lookup returned HTTP ${response.status}`);
        const user = await response.json();
        if (!user?.id) throw new Error("current-user lookup returned no Discord ID");
        GW.meId = user.id;
        ingestUser(user);
        identityError = null;
        const myChannel = GW.userVoiceChannel.get(user.id);
        if (myChannel) {
          try { unsafeWindow.__bnet_self_in_voice = true; } catch (_) {}
          subscribeToGuildVoice(GW.channels.get(myChannel)?.guild_id, myChannel);
        }
        recoverRenderedSelfVoice();
        scheduleRoster();
        log("recovered Discord identity after missed READY");
        return user.id;
      } catch (e) {
        identityError = e.message;
        warn("voice identity recovery:", e.message);
        return null;
      } finally { identityRecovery = null; }
    })();
    return identityRecovery;
  }

  function recoverRenderedSelfVoice() {
    if (!GW.meId || GW.userVoiceChannel.has(GW.meId) || !document.querySelector('[aria-label="Disconnect"]')) return;
    // A rendered self row plus the live Disconnect control proves membership.
    // Do not guess a channel from its name or the currently viewed chat URL.
    for (const row of document.querySelectorAll('[data-list-item-id^="voiceuser-"]')) {
      const match = row.getAttribute("data-list-item-id")?.match(/^voiceuser[-_](\d+)[-_](\d+)$/);
      if (!match || match[2] !== GW.meId) continue;
      const channel = GW.channels.get(match[1]);
      const link = row.closest('li, [class*="containerDefault"]')?.querySelector('a[href^="/channels/"]');
      const guildId = channel?.guild_id || link?.getAttribute("href")?.match(/^\/channels\/(\d+)\//)?.[1];
      if (guildId !== VOICE_GUILD) continue;
      handleVoiceStateUpdate({ user_id: GW.meId, channel_id: match[1], guild_id: guildId });
      subscribeToGuildVoice(guildId, match[1]);
      break;
    }
  }
  let moderationBusy = false;

  function scheduleRoster() {
    if (rosterTimer) return;
    rosterTimer = setTimeout(() => { rosterTimer = null; pushRoster(); }, 180);
  }

  function voiceSnapshot() {
    let channelId = GW.userVoiceChannel.get(GW.meId) || null;
    const ch = GW.channels.get(channelId);
    if (ch?.guild_id !== VOICE_GUILD) channelId = null;
    if (channelId) lastVoiceChannel = channelId;
    const speaking = new Set();
    // Substring class selectors over the whole DOM; skip them out of voice.
    for (const row of channelId ? document.querySelectorAll(VOICE_USER_SELECTOR) : []) {
      if (row.closest("#bnetswitch-voice")) continue;
      if (row.matches('[class*="speaking"]') || row.querySelector('[class*="speaking"]')) {
        const id = extractUserIdFromRow(row);
        if (id) speaking.add(id);
      }
    }
    const owner = voiceOwners.get(channelId);
    const members = [...(GW.voiceStates.get(channelId) || [])].sort().map((id) => {
      const user = GW.users.get(id);
      const member = GW.members.get(`${VOICE_GUILD}:${id}`);
      const avatar = member?.rendered_avatar_url || (member?.avatar
        ? `https://cdn.discordapp.com/guilds/${VOICE_GUILD}/users/${id}/avatars/${member.avatar}.png?size=64`
        : user?.avatar
        ? `https://cdn.discordapp.com/avatars/${id}/${user.avatar}.png?size=64`
        : `https://cdn.discordapp.com/embed/avatars/${Number((BigInt(id) >> 22n) % 6n)}.png`);
      return { user_id: id, nickname: member ? (member.nick || user?.global_name || user?.username || "Unknown user") : displayNameFor(id) || "Unknown user", avatar_url: avatar, speaking: speaking.has(id) };
    });
    return { channel_id: channelId, channel_name: channelId ? ch?.name : null,
      guild_id: channelId ? VOICE_GUILD : null, me_id: GW.meId,
      owner_id: owner?.id || null, owner_evidence: owner?.evidence || null, members };
  }

  async function pushRoster() {
    if (!GW.meId) await recoverCurrentUser();
    if (!GW.meId) return;
    recoverRenderedSelfVoice();
    hydrateVoiceRoster();
    if (rosterInFlight) { rosterDirty = true; return; }
    const snapshot = voiceSnapshot();
    const json = JSON.stringify(snapshot);
    if (json === lastRosterJSON && Date.now() - lastRosterSent < 20000) return;
    // Speaker changes can happen several times a second. Keep them on one
    // native socket instead of leaking a GM request record per transition.
    if (!voiceSocket && typeof WebSocket !== "undefined" && Date.now() >= voiceSocketRetryAt) {
      try {
        voiceSocket = new WebSocket(`ws://127.0.0.1:7172/voice/live?token=${encodeURIComponent(BNETSWITCH_TOKEN)}&session=${encodeURIComponent(SESSION_ID)}`);
        voiceSocket.onopen = () => { voiceSocketLastAckAt = Date.now(); lastRosterJSON = ""; scheduleRoster(); };
        voiceSocket.onmessage = (event) => {
          try {
            const response = JSON.parse(event.data);
            voiceSocketLastAckAt = Date.now();
            if (response.ignored) { voiceHistoryOpen = false; renderVoiceSidebar({ channel_id: null }); }
            else { voiceFlags = response.flags || {}; renderVoiceSidebar(response.current, response.storage_error); }
          } catch (e) { debug("voice socket response:", e.message); }
        };
        voiceSocket.onerror = () => voiceSocket?.close();
        voiceSocket.onclose = () => { voiceSocket = null; voiceSocketRetryAt = Date.now() + 60000; lastRosterJSON = ""; scheduleRoster(); };
      } catch (_) { voiceSocket = null; voiceSocketRetryAt = Date.now() + 60000; }
    }
    if (voiceSocket?.readyState === 1 && Date.now() - voiceSocketLastAckAt > 60000) voiceSocket.close();
    if (voiceSocket?.readyState === 1) {
      voiceSocket.send(json); lastRosterJSON = json; lastRosterSent = Date.now();
      return;
    }
    // Browsers which block loopback WebSockets retain the GM fallback.
    // Throttle transitions to at most one request/sec and always send the
    // latest state, avoiding an unbounded backlog.
    if (Date.now() - lastRosterAttemptAt < 1000) { scheduleRoster(); return; }
    lastRosterAttemptAt = Date.now();
    rosterInFlight = true;
    try {
      const response = await bnetRequest("POST", "/voice/roster", snapshot);
      if (!response?.ignored) {
        lastRosterJSON = json; lastRosterSent = Date.now();
        voiceFlags = response?.flags || voiceFlags;
        renderVoiceSidebar(response?.current || snapshot, response?.storage_error);
      } else { voiceHistoryOpen = false; renderVoiceSidebar({ channel_id: null }); }
    } catch (e) {
      renderVoiceSidebar(snapshot, "History offline: " + e.message);
    } finally {
      rosterInFlight = false;
      if (rosterDirty) { rosterDirty = false; scheduleRoster(); }
    }
  }

  function postVoiceEvidence(event) {
    const member = GW.users.get(event.user_id);
    if (member && !event.member) event.member = { user_id: event.user_id, nickname: displayNameFor(event.user_id) || "Unknown user",
      avatar_url: member.avatar ? `https://cdn.discordapp.com/avatars/${event.user_id}/${member.avatar}.png?size=64` : null };
    return bnetRequest("POST", "/voice/evidence", {
      me_id: GW.meId || "", timestamp_ms: Date.now(), owner_id: voiceOwners.get(event.channel_id)?.id || null,
      ...event,
    }).then(() => { lastRosterJSON = ""; scheduleRoster(); }).catch((e) => { warn("voice evidence not saved:", e.message); showVoiceNotice("History write failed: " + e.message); });
  }

  function observeConnectDenials(channel) {
    if (!Array.isArray(channel.permission_overwrites)) return;
    const denied = new Set(channel.permission_overwrites.filter((o) => String(o.type) === "1" && (BigInt(o.deny || "0") & 1048576n) !== 0n).map((o) => o.id));
    const old = connectDenials.get(channel.id);
    connectDenials.set(channel.id, denied);
    // Initial permissions aren't evidence of a newly performed ban.
    if (!old || (channel.id !== lastVoiceChannel && channel.id !== GW.userVoiceChannel.get(GW.meId))) return;
    for (const id of denied) {
      if (old.has(id)) continue;
      postVoiceEvidence({ event_id: `deny:${channel.id}:${id}:${Date.now()}`, kind: "connect_denied", channel_id: channel.id,
        user_id: id, actor_id: null, evidence: "CHANNEL_UPDATE added a member CONNECT deny; actor unknown (not inferred from owner)" });
    }
  }

  function observeModerationMessage(msg) {
    if (!msg.author?.bot || !msg.id) return;
    const channel = GW.channels.get(msg.channel_id);
    if (channel?.guild_id !== VOICE_GUILD && msg.guild_id !== VOICE_GUILD) return;
    // Accept explicit bot evidence only, never infer ownership from join order.
    for (const embed of msg.embeds || []) {
      const fields = embed.fields || [];
      const vc = fields.find((f) => /^(voice channel|channel)$/i.test(f.name))?.value?.match(/<#(\d+)>/)?.[1];
      const owner = fields.find((f) => /^(owner|channel owner)$/i.test(f.name))?.value?.match(/<@!?(\d+)>/)?.[1];
      if (vc && owner) {
        const evidence = `bot message ${msg.id}: explicit Owner field`;
        voiceOwners.set(vc, { id: owner, evidence });
        postVoiceEvidence({ event_id: `owner:${msg.id}:${owner}`, kind: "owner", channel_id: vc, user_id: owner, evidence });
        scheduleRoster();
      }
      const actor = fields.find((f) => /^(banned by|moderator|actor)$/i.test(f.name))?.value?.match(/<@!?(\d+)>/)?.[1];
      const target = fields.find((f) => /^(banned user|banned member)$/i.test(f.name))?.value?.match(/<@!?(\d+)>/)?.[1];
      if (vc && actor && target) postVoiceEvidence({ event_id: `ban:${msg.id}:${target}`, kind: "ban", channel_id: vc,
        actor_id: actor, user_id: target, evidence: `bot message ${msg.id}: explicit Banned User and Banned By fields` });
    }
    const text = [msg.content || "", ...(msg.embeds || []).map((e) => e.description || "")].join("\n");
    const ban = text.match(/<@!?(\d+)>\s+(?:has\s+)?banned\s+<@!?(\d+)>\s+from\s+<#(\d+)>/i);
    if (ban) postVoiceEvidence({ event_id: `ban:${msg.id}:${ban[2]}`, kind: "ban", channel_id: ban[3],
      actor_id: ban[1], user_id: ban[2], evidence: `bot message ${msg.id}: ${ban[0]}` });
  }

  function showVoiceNotice(text) {
    moderationNotice = text;
    const status = voiceSidebar?.querySelector('[data-voice-status]');
    if (status) status.textContent = text;
  }

  function renderVoiceSidebar(snapshot, error) {
    if (!document.body) return;
    if (snapshot.channel_id) voiceHistoryOpen = true;
    if (!snapshot.channel_id && !voiceHistoryOpen) {
      voiceSidebar?.remove(); voiceSidebar = null;
      if (voicePadding !== null) { document.body.style.paddingRight = voicePadding; voicePadding = null; }
      if (voiceAppStyle) {
        for (const [key, value, priority] of voiceAppStyle.values) voiceAppStyle.element.style.setProperty(key, value, priority);
        voiceAppStyle = null;
      }
      sidebarChannelId = null;
      return;
    }
    if (snapshot.channel_id !== sidebarChannelId) { sidebarChannelId = snapshot.channel_id; voiceSelectedId = null; moderationNotice = ""; }
    if (!voiceSidebar) {
      voicePadding = document.body.style.paddingRight;
      document.body.style.paddingRight = "320px";
      const app = document.getElementById("app-mount");
      if (app) {
        document.body.style.paddingRight = voicePadding;
        voiceAppStyle = { element: app, values: ["width", "right"].map((key) => [key, app.style.getPropertyValue(key), app.style.getPropertyPriority(key)]) };
        app.style.setProperty("width", "calc(100% - 320px)", "important");
        app.style.setProperty("right", "320px", "important");
      }
      voiceSidebar = document.createElement("aside");
      voiceSidebar.id = "bnetswitch-voice";
      voiceSidebar.setAttribute("aria-label", "bnetswitch voice members");
      voiceSidebar.style.cssText = "position:fixed;right:0;top:0;bottom:0;width:304px;padding:8px;background:#17191e;color:#eee;z-index:10000;overflow:auto;font:14px sans-serif";
      document.body.appendChild(voiceSidebar);
    }
    voiceSidebar.replaceChildren();
    const heading = document.createElement("h3");
    heading.textContent = snapshot.channel_name || "Voice disconnected — history";
    voiceSidebar.appendChild(heading);
    const owner = document.createElement("div");
    owner.textContent = snapshot.owner_id ? `Owner: ${displayNameFor(snapshot.owner_id) || "Unknown"} (${snapshot.owner_id})` : "Owner: unknown — awaiting bot evidence";
    voiceSidebar.appendChild(owner);
    // Keep a departed selection pinned; a quick shortcut must not silently
    // retarget the next person when the selected user leaves.
    if (voiceSelectedId === null) voiceSelectedId = snapshot.members.find((m) => m.user_id !== GW.meId)?.user_id || null;
    for (const member of snapshot.members) {
      const flags = voiceFlags[member.user_id] || {};
      const row = document.createElement("button");
      row.type = "button";
      row.style.cssText = `display:flex;align-items:center;gap:8px;width:100%;padding:8px;margin:6px 0;color:inherit;text-align:left;background:${member.speaking ? "#185338" : "#292b32"};border:2px solid ${member.user_id === voiceSelectedId ? "#79baff" : "transparent"}`;
      row.setAttribute("aria-pressed", String(member.user_id === voiceSelectedId));
      const avatar = document.createElement("img"); avatar.src = member.avatar_url; avatar.width = 40; avatar.height = 40; avatar.alt = ""; avatar.style.borderRadius = "50%";
      const name = document.createElement("span");
      name.textContent = `${member.speaking ? "● " : ""}${member.nickname} (${member.user_id})${member.user_id === snapshot.owner_id ? " 👑" : ""}`;
      if (member.joined_at_ms) { const elapsed = Math.max(0, Math.floor((Date.now() - member.joined_at_ms) / 1000)); name.textContent += ` · ${Math.floor(elapsed / 60)}m ${elapsed % 60}s`; }
      name.style.overflowWrap = "anywhere";
      const tags = [flags.banned_by_me && "BANNED BY ME", flags.ban_requested && !flags.banned_by_me && "BAN REQUESTED (unconfirmed)", flags.banned_me && "BANNED ME", flags.troll && "TROLL"].filter(Boolean);
      if (tags.length) { name.appendChild(document.createElement("br")); const badge = document.createElement("strong"); badge.textContent = tags.join(" · "); badge.style.color = "#ffac83"; name.appendChild(badge); }
      row.append(avatar, name);
      row.onclick = () => { voiceSelectedId = member.user_id; renderVoiceSidebar(snapshot, error); };
      voiceSidebar.appendChild(row);
    }
    for (const [label, operation] of [["Ban selected (Alt+B)", "ban"], ["Claim VC (Alt+C)", "claim"], ["Flag troll (Alt+T)", "troll"]]) {
      const button = document.createElement("button"); button.textContent = label; button.style.margin = "4px";
      button.disabled = !snapshot.channel_id || (operation !== "claim" && (!snapshot.members.some((m) => m.user_id === voiceSelectedId) || voiceSelectedId === GW.meId));
      button.onclick = () => requestVoiceModeration(operation);
      voiceSidebar.appendChild(button);
    }
    const history = document.createElement("button"); history.textContent = voiceHistoryEvents ? "Hide voice history" : "Recent voice history";
    history.onclick = async () => {
      try {
        voiceHistoryEvents = voiceHistoryEvents ? null : await bnetRequest("GET", "/voice/history");
        renderVoiceSidebar(snapshot, error);
      } catch (e) { showVoiceNotice(e.message); }
    };
    voiceSidebar.appendChild(history);
    if (voiceHistoryEvents) {
      const pre = document.createElement("pre"); pre.style.cssText = "white-space:pre-wrap;font-size:11px";
      pre.textContent = voiceHistoryEvents.slice(-30).reverse().map((e) => `${new Date(e.timestamp_ms).toLocaleString()} ${e.kind}\n${e.user_id || ""} actor=${e.actor_id || "unknown"} owner=${e.owner_id || "unknown"}${e.duration_ms != null ? ` ${Math.round(e.duration_ms / 1000)}s` : ""}\n${e.evidence}`).join("\n\n");
      voiceSidebar.appendChild(pre);
    }
    if (!snapshot.channel_id) {
      const close = document.createElement("button"); close.textContent = "Close voice history";
      close.onclick = () => { voiceHistoryOpen = false; renderVoiceSidebar(snapshot); };
      voiceSidebar.appendChild(close);
    }
    const status = document.createElement("p"); status.dataset.voiceStatus = "";
    status.textContent = error || moderationNotice || "Speaking highlights use Discord's visible voice indicators. Ban attribution requires explicit bot evidence.";
    voiceSidebar.appendChild(status);
  }

  async function requestVoiceModeration(operation) {
    try {
      const snapshot = voiceSnapshot();
      await bnetRequest("POST", "/voice/moderate", { channel_id: snapshot.channel_id, user_id: voiceSelectedId, operation });
      showVoiceNotice(operation === "troll" ? "Flag updated" : "Queued " + operation);
      lastRosterJSON = ""; scheduleRoster();
    } catch (e) { showVoiceNotice(e.message); }
  }

  function discordOptionId(element) {
    // Discord doesn't always expose select values as DOM attributes. Read
    // the option component's own React props, stopping before the menu or
    // combobox (whose value belongs to the selection, not this option).
    const key = Object.keys(element).find((key) => key.startsWith("__reactFiber$"));
    let fiber = key ? element[key] : null;
    for (let depth = 0; fiber && depth < 5; depth++, fiber = fiber.return) {
      const props = fiber.memoizedProps || {};
      if (props.role === "listbox" || props.role === "combobox" || Array.isArray(props.options)) break;
      const candidates = [props.option?.value, props.user?.id, props.channel?.id, props.data?.user?.id, props.data?.channel?.id];
      if (props.role === "option" || props.onSelect || props.isSelected !== undefined) candidates.push(props.value);
      const id = candidates.find((value) => typeof value === "string" && /^\d{15,25}$/.test(value));
      if (id) return id;
    }
    return null;
  }

  function messageComponents(message) {
    const result = [];
    const visit = (components) => {
      for (const component of components || []) {
        if (component.custom_id) result.push(component);
        visit(component.components);
      }
    };
    visit(message.components);
    return result;
  }

  async function discordInteractionRequest(path, body = null) {
    const token = getAuthToken();
    if (!token) throw new Error("Discord authorization not captured yet; reload Discord before retrying");
    const headers = { authorization: token, accept: "*/*" };
    if (body) headers["content-type"] = "application/json";
    if (usw.__bnet_super_props) headers["x-super-properties"] = usw.__bnet_super_props;
    if (usw.__bnet_locale) headers["x-discord-locale"] = usw.__bnet_locale;
    const response = await fetch("/api/v9" + path, {
      method: body ? "POST" : "GET", headers, credentials: "include",
      ...(body ? { body: JSON.stringify(body) } : {}),
    });
    if (!response.ok) {
      const error = await response.json().catch(() => ({}));
      throw new Error(`Discord interaction HTTP ${response.status}: ${error.message || "request rejected"}`);
    }
    if (response.status === 204) return null;
    return response.json().catch(() => null);
  }

  async function submitMessageComponent(message, component, values = null, action = null) {
    const sessionId = usw.__bnet_gateway_session_id || GW.discordSessionId;
    if (!sessionId) throw new Error("Discord session ID unavailable; reload Discord before retrying");
    const applicationId = message.application_id || (message.author?.bot && message.author.id);
    if (!applicationId || !message.id || !component.custom_id) throw new Error("bot interaction metadata is incomplete");
    const clockNonce = BigInt(Date.now() - 1420070400000) << 22n;
    interactionNonce = clockNonce > interactionNonce ? clockNonce : interactionNonce + 1n;
    const nonce = String(interactionNonce);
    componentOutcomes.set(nonce, { success: null, error: null, action, stage: Number(component.type) === 2 ? "button" : "dropdown" });
    while (componentOutcomes.size > 64) componentOutcomes.delete(componentOutcomes.keys().next().value);
    const data = { component_type: Number(component.type), custom_id: component.custom_id };
    if (values) data.values = values;
    const response = await discordInteractionRequest("/interactions", {
      type: 3, nonce, guild_id: VOICE_GUILD, channel_id: INTERFACE_CHANNEL,
      message_id: message.id, application_id: applicationId, session_id: sessionId,
      message_flags: Number(message.flags) || 0, data,
    });
    if (componentOutcomes.get(nonce)?.error) throw new Error(componentOutcomes.get(nonce).error);
    if (response?.message?.components) noteInterfaceMessage({ channel_id: INTERFACE_CHANNEL, ...response.message });
    return nonce;
  }

  function dropdownValues(component, action) {
    const type = Number(component.type);
    const target = action.operation === "ban" ? action.user_id : action.channel_id;
    if (type === 3) {
      const matches = (component.options || []).filter((option) => typeof option.value === "string" &&
        (option.value === target || new RegExp(`(?:^|\\D)${target}(?:\\D|$)`).test(option.value)));
      return matches.length === 1 ? [matches[0].value] : null;
    }
    if (action.operation === "ban" && (type === 5 || type === 7)) return [target];
    if (action.operation === "claim" && type === 8) {
      const channelType = GW.channels.get(target)?.type;
      if (component.channel_types?.length && channelType != null && !component.channel_types.includes(channelType)) return null;
      return [target];
    }
    return null;
  }

  async function findBackgroundDropdown(source, action, baseline, submittedAt, assertTarget, buttonNonce) {
    const applicationId = source.application_id || source.author.id;
    for (let attempt = 0; attempt < 80; attempt++) {
      assertTarget();
      if (componentOutcomes.get(buttonNonce)?.error) throw new Error(componentOutcomes.get(buttonNonce).error);
      if (attempt % 10 === 0) refreshInterfaceSnapshot();
      const candidates = [];
      for (const cached of interfaceMessages.values()) {
        const message = cached.message;
        if (cached.observed_at < submittedAt || baseline.get(message.id) === cached.fingerprint) continue;
        if ((message.application_id || message.author?.id) !== applicationId) continue;
        const metadata = message.interaction_metadata || message.interaction;
        const actor = metadata?.user?.id || metadata?.user_id;
        if (actor && actor !== GW.meId) continue;
        const origin = metadata?.interacted_message_id || metadata?.interactedMessageId || metadata?.message_id;
        if (origin && origin !== source.id) continue;
        // Never reuse a dropdown left over from an earlier moderation action.
        let freshlyCreated = false;
        try { freshlyCreated = Number((BigInt(message.id) >> 22n) + 1420070400000n) >= submittedAt - 1000; } catch (_) {}
        if (message.id !== source.id && origin !== source.id && !(actor === GW.meId && freshlyCreated) && !((Number(message.flags) & 64) && freshlyCreated)) continue;
        for (const component of messageComponents(message)) {
          if (component.disabled || ![3, 5, 7, 8].includes(Number(component.type))) continue;
          const values = dropdownValues(component, action);
          if (values) candidates.push({ message, component, values });
        }
      }
      if (candidates.length > 1) throw new Error("ambiguous bot dropdown responses; no selection submitted");
      if (candidates.length === 1) return candidates[0];
      await sleep(100);
    }
    throw new Error("bot dropdown response or selected Discord ID was not available; no dropdown selection submitted");
  }

  async function moderateVoiceViaInterface(action) {
    if (moderationBusy) throw new Error("another voice moderation action is in progress");
    moderationBusy = true;
    const assertTarget = () => {
      if (GW.userVoiceChannel.get(GW.meId) !== action.channel_id) throw new Error("voice channel changed");
      if (action.operation === "ban" && (!GW.voiceStates.get(action.channel_id)?.has(action.user_id) || action.user_id === GW.meId)) throw new Error("target left voice or is yourself");
    };
    try {
      assertTarget();
      if (!matchesVoiceOperation(action.operation)) throw new Error("unsupported voice moderation operation");
      refreshInterfaceSnapshot();
      const messages = await discordInteractionRequest(`/channels/${INTERFACE_CHANNEL}/messages?limit=50`);
      if (!Array.isArray(messages)) throw new Error("interface messages could not be read");
      let control = null;
      for (const message of messages) {
        noteInterfaceMessage(message);
        if (!message.author?.bot) continue;
        const buttons = messageComponents(message).filter((c) => Number(c.type) === 2 && !c.disabled &&
          new RegExp(`^(?:${action.operation}|${action.operation} (?:user|member|channel|voice channel))$`, "i").test((c.label || "").replace(/[^a-z\s]/gi, "").trim()));
        if (buttons.length > 1) throw new Error("ambiguous interface buttons; no interaction submitted");
        if (buttons.length === 1 && !control) control = { message, component: buttons[0] };
      }
      if (!control) throw new Error(`${action.operation} button metadata was not found in the interface channel`);
      const baseline = new Map([...interfaceMessages].map(([id, entry]) => [id, entry.fingerprint]));
      const submittedAt = Date.now();
      assertTarget();
      const buttonNonce = await submitMessageComponent(control.message, control.component, null, action);
      const dropdown = await findBackgroundDropdown(control.message, action, baseline, submittedAt, assertTarget, buttonNonce);
      assertTarget();
      await submitMessageComponent(dropdown.message, dropdown.component, dropdown.values, action);
      await postVoiceEvidence({ event_id: `request:${action.id}`, kind: `${action.operation}_requested`, channel_id: action.channel_id,
        user_id: action.operation === "claim" ? GW.meId : action.user_id, actor_id: GW.meId, evidence: "background interface button and dropdown interactions submitted; awaiting bot confirmation (not a confirmed ban/claim)" });
      showVoiceNotice("Background request sent; awaiting bot confirmation");
      // Also pick up delayed ephemeral confirmations from the client cache
      // when they aren't delivered through the tapped gateway connection.
      for (const delay of [500, 1500, 4000]) setTimeout(refreshInterfaceSnapshot, delay);
    } catch (e) {
      await postVoiceEvidence({ event_id: `failed:${action.id}`, kind: "moderation_failed", channel_id: action.channel_id, user_id: action.user_id,
        actor_id: GW.meId, evidence: e.message });
      showVoiceNotice(`${action.operation} failed: ${e.message}`);
      throw e;
    } finally { moderationBusy = false; }
  }

  function matchesVoiceOperation(operation) { return operation === "ban" || operation === "claim"; }

  document.addEventListener("keydown", (event) => {
    if (!event.altKey || event.ctrlKey || event.metaKey || event.repeat || !voiceSidebar || event.target.closest('input, textarea, [contenteditable="true"]')) return;
    const operation = { b: "ban", c: "claim", t: "troll" }[event.key.toLowerCase()];
    if (operation) { event.preventDefault(); requestVoiceModeration(operation); }
  });
  const voiceObserver = new MutationObserver((records) => {
    // Discord rewrites classes all over the call view many times a second;
    // test the cheap per-node match before any ancestor walk.
    const triggered = records.some((r) => {
      const hit = r.type === "attributes"
        ? r.target.matches?.(VOICE_USER_SELECTOR) ?? false
        : r.target.closest?.(VOICE_USER_SELECTOR) != null ||
          [...r.addedNodes].some((n) => n.nodeType === 1 && (n.matches?.(VOICE_USER_SELECTOR) || n.querySelector?.(VOICE_USER_SELECTOR)));
      return hit && !r.target.closest?.("#bnetswitch-voice");
    });
    if (triggered) scheduleRoster();
  });
  const observeVoiceDOM = () => {
    if (!document.documentElement) return;
    voiceObserver.observe(document.documentElement, { subtree: true, childList: true, attributes: true, attributeFilter: ["class", "src", "href"] });
    scheduleRoster();
  };
  if (document.documentElement) observeVoiceDOM();
  else document.addEventListener("DOMContentLoaded", observeVoiceDOM, { once: true });

  (typeof unsafeWindow !== "undefined" ? unsafeWindow : window).bnetswitchVoiceDiagnose = () => ({
    version: USERSCRIPT_VERSION,
    roster: voiceSnapshot(),
    gateway_ready_observed: GW.ready,
    identity_error: identityError,
    hydration: rosterHydration,
    interface_channel: INTERFACE_CHANNEL,
    background_interactions: { session_available: !!(GW.discordSessionId || usw.__bnet_gateway_session_id), cached_messages: interfaceMessages.size, last_status: moderationNotice },
    interface_buttons: [...document.querySelectorAll(`main [id^="chat-messages-${INTERFACE_CHANNEL}-"] button, [data-list-item-id^="chat-messages-${INTERFACE_CHANNEL}-"] button`)].map((el) => el.textContent.trim()),
    dropdown_options: [...document.querySelectorAll('[role="option"], option')].map((el) => ({ label: el.textContent, id: el.getAttribute("data-value") || el.getAttribute("value") || discordOptionId(el) || extractUserIdFromRow(el) })),
  });

  async function reportVoiceStatus(force = false) {
    scheduleRoster();
    if (!GW.meId) return;
    const myVC = GW.userVoiceChannel.get(GW.meId);
    const ch = myVC ? GW.channels.get(myVC) : null;
    const payload = {
      in_voice: !!myVC,
      voice_channel_id: myVC || null,
      voice_channel_name: ch?.name || null,
    };
    const json = JSON.stringify(payload);
    const stale = Date.now() - __bnet_last_status_at > STATUS_HEARTBEAT_MS;
    if (!force && json === __bnet_last_status_json && !stale) return;
    __bnet_last_status_json = json;
    __bnet_last_status_at = Date.now();
    try {
      await bnetRequest("POST", "/status", payload);
    } catch (e) {
      // Let the next tick retry; don't cache a payload we failed to send.
      __bnet_last_status_json = null;
    }
  }

  // ============================================================================
  // Ctrl/Cmd+click a voice-channel member -> copy the name shown for them
  //
  // We copy the name displayed in the voice channel, following Discord's
  // priority: server nickname > global display name > username (see
  // displayNameFor / ingestUser). Names are cached from gateway events,
  // notably VOICE_STATE_UPDATE which carries member.user + member.nick for
  // everyone in a VC.
  //
  // On a ctrl (or cmd, on macOS) + left-click that lands on a voice-user
  // row, we resolve the row to a user_id, look up the name, and copy it.
  // If it isn't cached yet we fall back to a REST /profile fetch using the
  // auth token we already capture for backfill. A small toast confirms.
  //
  // We intentionally scope to voice rows so we don't hijack ctrl+click
  // elsewhere (links, messages). The selectors below are heuristics over
  // Discord's obfuscated class names; if Discord renames things, update
  // VOICE_USER_SELECTOR / extractUserIdFromRow (bnetswitchLfgDiagnose
  // reports cached-user counts to help debug).
  // ============================================================================

  // Match both the left-sidebar voice participant rows and the in-call
  // user tiles. Class names carry a readable prefix before the CSS-module
  // hash (e.g. "voiceUser_efcaf8"), so substring matching is stable-ish.
  const VOICE_USER_SELECTOR =
    '[data-list-item-id^="voiceuser-"], [class*="voiceUser"], [class*="voiceState"], [class*="userTile"]';

  // Discord IDs are 17-20 digit snowflakes; bound the regex to avoid
  // matching hashes / sizes elsewhere in a URL.
  const SNOWFLAKE = "\\d{15,25}";
  const AVATAR_URL_RES = [
    new RegExp("/avatars/(" + SNOWFLAKE + ")/"),                       // global avatar
    new RegExp("/users/(" + SNOWFLAKE + ")/avatars/"),                 // per-guild member avatar (partial)
    new RegExp("/guilds/" + SNOWFLAKE + "/users/(" + SNOWFLAKE + ")/"),// per-guild member avatar (full)
  ];

  function userIdFromUrl(s) {
    if (!s) return null;
    for (const re of AVATAR_URL_RES) {
      const m = s.match(re);
      if (m) return m[1];
    }
    return null;
  }

  function userIdFromListItemId(v) {
    if (!v) return null;
    // "voiceuser-<channelId>-<userId>" / "member-<...>-<userId>" (sep may be - or _)
    const m =
      v.match(new RegExp("(?:voiceuser|member)[-_]?" + SNOWFLAKE + "[-_](" + SNOWFLAKE + ")", "i")) ||
      v.match(new RegExp("(" + SNOWFLAKE + ")\\s*$")); // trailing id as last resort
    return m ? m[1] : null;
  }

  /** Resolve a user_id from a clicked voice-user row by scanning the row
   *  and all its descendants for any id-bearing attribute. Covers:
   *    - data-list-item-id="voiceuser-<chan>-<user>"
   *    - data-user-id
   *    - <img src>, SVG <image href>/<image xlink:href>  (voice avatars
   *      are SVG <image> for the speaking-ring, NOT <img>)
   *    - style="background-image:url(...avatars/<id>...)"
   */
  function extractUserIdFromRow(row) {
    if (!row) return null;

    // Fast path: the per-user list-item id on the row itself.
    let hit = userIdFromListItemId(row.getAttribute && row.getAttribute("data-list-item-id"));
    if (hit) return hit;

    const els = [row];
    if (row.querySelectorAll) {
      for (const el of row.querySelectorAll("*")) els.push(el);
    }
    for (const el of els) {
      if (!el.getAttribute) continue;

      hit = userIdFromListItemId(el.getAttribute("data-list-item-id"));
      if (hit) return hit;

      const du = el.getAttribute("data-user-id");
      if (du && new RegExp("^" + SNOWFLAKE + "$").test(du)) return du;

      // src (img), href / xlink:href (SVG image used for voice avatars)
      hit =
        userIdFromUrl(el.getAttribute("src")) ||
        userIdFromUrl(el.getAttribute("href")) ||
        userIdFromUrl(el.getAttribute("xlink:href"));
      if (hit) return hit;

      // background-image: url(...)
      if (el.style && el.style.backgroundImage) {
        hit = userIdFromUrl(el.style.backgroundImage);
        if (hit) return hit;
      }
    }
    return null;
  }

  /** Look up (or fetch) the name shown for a user in the voice channel
   *  (server nickname > display name > username), copy it, and toast the
   *  result. Returns true if a name was copied. Exposed on window as
   *  bnetswitchCopyMemberName for manual testing. */
  async function copyMemberNameForUser(userId) {
    if (!userId) return false;
    let name = displayNameFor(userId);
    if (!name) name = await fetchDisplayName(userId);

    if (!name) {
      showToast("No name found for " + userId);
      log("name-copy: no name cached for", userId);
      return false;
    }
    copyToClipboard(name);
    showToast('Copied name "' + name + '"');
    log("name-copy: copied", JSON.stringify(name), "for", userId);
    return true;
  }

  // Set `__bnet_tag_debug = true` from the console to get a verbose log of
  // every ctrl/cmd+click: whether a voice row matched, the element's class
  // chain (so we can fix selectors if Discord renamed things), the resolved
  // user id, and the cached tag. One-shot way to diagnose "nothing copied".
  function tagDebugEnabled() {
    try { return !!usw.__bnet_tag_debug; } catch (_) { return false; }
  }
  function describeEl(el, depth = 5) {
    const parts = [];
    let cur = el;
    for (let i = 0; i < depth && cur && cur.nodeType === 1; i++) {
      const cls = (cur.className && cur.className.toString && cur.className.toString()) || "";
      const lid = cur.getAttribute && cur.getAttribute("data-list-item-id");
      parts.push(
        cur.tagName.toLowerCase() +
          (cls ? "." + cls.trim().split(/\s+/).join(".") : "") +
          (lid ? "[data-list-item-id=" + lid + "]" : "")
      );
      cur = cur.parentElement;
    }
    return parts.join("  <  ");
  }

  function onVoiceUserCtrlClick(e) {
    if (GM_getValue("tag_copy_enabled", true) === false) return;
    if (!(e.ctrlKey || e.metaKey)) return;
    if (e.button !== 0) return;
    const dbg = tagDebugEnabled();
    const closest = (sel) => e.target && e.target.closest && e.target.closest(sel);
    // Prefer the unambiguous per-user list-item; fall back to class match.
    const row = closest('[data-list-item-id^="voiceuser-"]') || closest(VOICE_USER_SELECTOR);
    if (!row) {
      if (dbg) {
        console.log(
          "[bnetswitch-lfg] name-copy DEBUG: ctrl/cmd+click but NO voice row matched.\n" +
            "  selector: " + VOICE_USER_SELECTOR + "\n" +
            "  target chain: " + describeEl(e.target)
        );
      }
      return; // not a voice member -- let Discord handle the click
    }
    const userId = extractUserIdFromRow(row);
    if (dbg) {
      const entry = userId ? GW.users.get(userId) : null;
      console.log(
        "[bnetswitch-lfg] name-copy DEBUG: voice row matched.\n" +
          "  row chain: " + describeEl(row) + "\n" +
          "  resolved userId: " + (userId || "(none)") + "\n" +
          "  cached entry: " + (entry ? JSON.stringify(entry) : "(not cached)") + "\n" +
          "  row.outerHTML[0..400]: " + (row.outerHTML || "").slice(0, 400)
      );
    }
    if (!userId) {
      warn("name-copy: ctrl+click matched a voice row but couldn't resolve a user id " +
           "(set __bnet_tag_debug=true and re-click to dump the DOM)");
      return;
    }
    // We're claiming this gesture; stop Discord's default ctrl+click.
    e.preventDefault();
    e.stopPropagation();
    copyMemberNameForUser(userId).catch((err) =>
      warn("name-copy failed:", err && err.message)
    );
  }

  /** REST fallback when the user isn't in our gateway cache: fetch their
   *  profile with the captured auth token. Note this yields the global
   *  display name / username, NOT a per-server nickname (that needs the
   *  guild-member endpoint). For people actually in the voice channel the
   *  gateway cache almost always hits, so this is a rare path. */
  async function fetchDisplayName(userId) {
    const token = getAuthToken();
    if (!token) {
      debug("name-copy: no auth token for REST profile fallback");
      return null;
    }
    try {
      const res = await fetch(
        "/api/v9/users/" + userId + "/profile?with_mutual_guilds=false",
        { headers: { authorization: token, accept: "*/*" }, credentials: "include" }
      );
      if (!res.ok) {
        debug("name-copy: profile fetch", userId, "->", res.status);
        return null;
      }
      const body = await res.json();
      const user = body.user || body;
      if (user) ingestUser(user); // cache for next time
      return (user && (user.global_name || user.username)) || null;
    } catch (err) {
      debug("name-copy: profile fetch error:", err && err.message);
      return null;
    }
  }

  function copyToClipboard(text) {
    // GM_setClipboard is the most reliable (no focus/permission needs).
    try {
      if (typeof GM_setClipboard === "function") {
        GM_setClipboard(text, { type: "text", mimetype: "text/plain" });
        return;
      }
    } catch (_) {}
    // navigator.clipboard works here because we're inside a click gesture.
    try {
      if (navigator.clipboard && navigator.clipboard.writeText) {
        navigator.clipboard.writeText(text).catch(() => fallbackCopy(text));
        return;
      }
    } catch (_) {}
    fallbackCopy(text);
  }

  function fallbackCopy(text) {
    try {
      const ta = document.createElement("textarea");
      ta.value = text;
      ta.style.position = "fixed";
      ta.style.top = "-1000px";
      ta.style.opacity = "0";
      document.body.appendChild(ta);
      ta.focus();
      ta.select();
      document.execCommand("copy");
      ta.remove();
    } catch (err) {
      warn("clipboard copy failed:", err && err.message);
    }
  }

  // Minimal transient toast so the (otherwise invisible) clipboard copy
  // gives the user feedback. Reuses a single element.
  let __bnet_toast_el = null;
  let __bnet_toast_timer = null;
  function showToast(msg) {
    try {
      if (!__bnet_toast_el || !__bnet_toast_el.isConnected) {
        __bnet_toast_el = document.createElement("div");
        const s = __bnet_toast_el.style;
        s.position = "fixed";
        s.bottom = "28px";
        s.left = "50%";
        s.transform = "translateX(-50%)";
        s.zIndex = "100000";
        s.background = "rgba(30,31,34,0.96)";
        s.color = "#fff";
        s.font = "14px/1.4 'gg sans', 'Helvetica Neue', sans-serif";
        s.padding = "10px 16px";
        s.borderRadius = "8px";
        s.boxShadow = "0 4px 18px rgba(0,0,0,0.45)";
        s.pointerEvents = "none";
        s.transition = "opacity 0.2s ease";
        (document.body || document.documentElement).appendChild(__bnet_toast_el);
      }
      __bnet_toast_el.textContent = msg;
      __bnet_toast_el.style.opacity = "1";
      if (__bnet_toast_timer) clearTimeout(__bnet_toast_timer);
      __bnet_toast_timer = setTimeout(() => {
        if (__bnet_toast_el) __bnet_toast_el.style.opacity = "0";
      }, 2200);
    } catch (_) {}
  }

  // Expose for manual testing from the console:
  //   bnetswitchCopyMemberName("<user_id>")
  try {
    usw.bnetswitchCopyMemberName = copyMemberNameForUser;
  } catch (_) {}

  // ============================================================================
  // Hotkey: Ctrl+G -> jump to the latest message in the LFG channel
  //
  // We navigate Discord's SPA to /channels/<guild>/<channel>/<messageId>
  // using the newest message id we've tracked (latestWatchedMessageId).
  // Jumping to the newest message lands at the bottom of the channel and
  // works even if you're already viewing it but scrolled up. If we don't
  // have a message id yet we navigate to the channel root (also bottom).
  // ============================================================================

  function navigateSpa(path) {
    try {
      window.history.pushState(null, "", path);
      window.dispatchEvent(new PopStateEvent("popstate"));
      return true;
    } catch (e) {
      warn("hotkey: SPA navigate failed:", e && e.message);
      return false;
    }
  }

  // Best-effort "scroll to newest" for the case where we're already in the
  // channel: click Discord's "Jump To Present" bar if it's showing, else
  // shove the message scroller to the bottom. Selectors are heuristics.
  function scrollMessagesToBottom() {
    try {
      const jump = Array.from(document.querySelectorAll("button, div[role='button']"))
        .find((b) => /jump to present/i.test(b.textContent || ""));
      if (jump) {
        jump.click();
        return;
      }
      const scroller = document.querySelector(
        '[class*="messagesWrapper"] [class*="scroller"], main [class*="scroller"]'
      );
      if (scroller) scroller.scrollTop = scroller.scrollHeight;
    } catch (_) {}
  }

  function goToLatestLfgMessage() {
    const channelId = WATCHED_CHANNEL_IDS[0];
    if (!channelId) {
      showToast("No LFG channel configured");
      return;
    }
    const ch = GW.channels.get(channelId);
    const guildId = ch && ch.guild_id;
    if (!guildId) {
      showToast("LFG channel not located yet — open Discord a moment and retry");
      warn("hotkey: no guild_id for LFG channel", channelId, "(gateway not ready?)");
      return;
    }
    const base = "/channels/" + guildId + "/" + channelId;
    const path = latestWatchedMessageId ? base + "/" + latestWatchedMessageId : base;
    navigateSpa(path);
    // Nudge to the bottom shortly after in case we were already in-channel
    // (pushState to the same view won't re-scroll on its own).
    setTimeout(scrollMessagesToBottom, 500);
    showToast("Jumping to latest LFG message");
    log("hotkey: go to latest LFG ->", path);
  }

  function onHotkey(e) {
    if (GM_getValue("lfg_hotkey_enabled", true) === false) return;
    // Ctrl+G only (no Cmd/Alt/Shift) so we don't clash with Cmd+G find.
    if (!e.ctrlKey || e.metaKey || e.altKey || e.shiftKey) return;
    if ((e.key || "").toLowerCase() !== "g") return;
    e.preventDefault();
    e.stopPropagation();
    goToLatestLfgMessage();
  }

  // Manual trigger / testing from the console.
  try {
    usw.bnetswitchGoToLatestLfg = goToLatestLfgMessage;
  } catch (_) {}

  // ============================================================================
  // Nickname change UI walk (still DOM-based; Discord doesn't expose
  // self-rename through gateway from the user's side -- it's a REST PATCH)
  // ============================================================================

  async function sleep(ms) {
    return new Promise((r) => setTimeout(r, ms));
  }

  function setReactInputValue(input, value) {
    const nativeSetter = Object.getOwnPropertyDescriptor(
      window.HTMLInputElement.prototype,
      "value"
    ).set;
    nativeSetter.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
    input.dispatchEvent(new Event("change", { bubbles: true }));
  }

  function findNicknameInput() {
    const isWrongInput = (el) =>
      !el ||
      el.type === "file" ||
      el.getAttribute("aria-label") === "Search" ||
      el.getAttribute("role") === "combobox" ||
      (el.className || "").toString().includes("hiddenVisually") ||
      (el.className || "").toString().includes("comboBoxInput");

    // Fast path: Discord labels the field for screen readers. This
    // survives class-name churn, which the label walk below does not.
    const byLabel = document.querySelector(
      'input[aria-label*="Nickname" i], input[placeholder*="Nickname" i]'
    );
    if (byLabel && !isWrongInput(byLabel)) return byLabel;

    // Slow path: find the "Server Nickname" heading and walk forward to
    // the first plausible text input under it. The heading text has been
    // "Server Nickname" and "Nickname" at different times, so match
    // loosely instead of on an exact string.
    const allEls = document.querySelectorAll(
      'h1, h2, h3, h4, label, legend, [class*="title_"], [class*="formText"]'
    );
    for (const h of allEls) {
      const text = (h.textContent || "").trim();
      if (!/^(server\s+)?nickname$/i.test(text)) continue;
      // The input is sometimes a descendant of the label rather than a
      // sibling of the heading.
      const inner = h.querySelector?.('input[type="text"], input:not([type])');
      if (inner && !isWrongInput(inner)) return inner;
      let el = h.nextElementSibling;
      for (let depth = 0; depth < 6 && el; depth++) {
        const candidate = el.querySelector?.('input[type="text"], input:not([type])');
        if (candidate && !isWrongInput(candidate)) return candidate;
        el = el.nextElementSibling;
      }
    }
    return null;
  }

  /** Close any Discord modal that might be open. Used in finally to
   *  ensure we never leave the UI stuck after a failed nickname op.
   *  Safe to call when no modal is open (no-op).
   */
  function closeAnyModal() {
    const closeBtn = document.querySelector('button[aria-label="Close"]');
    if (closeBtn) {
      closeBtn.click();
      return;
    }
    document.dispatchEvent(
      new KeyboardEvent("keydown", {
        key: "Escape",
        code: "Escape",
        bubbles: true,
        keyCode: 27,
        which: 27,
      })
    );
  }

  /** The captured Discord auth token, from whichever world saw it first.
   *  Populated by the XHR/fetch header hooks installed in the page world
   *  (see "Auth token capture" above). */
  function getAuthToken() {
    return (
      __bnet_auth_token ||
      (typeof usw !== "undefined" && usw.__bnet_auth_token) ||
      null
    );
  }

  /** Set our per-server nickname through Discord's REST API.
   *
   *  This is the exact request Discord's own client fires when you hit
   *  Save in the per-server profile modal:
   *
   *      PATCH /api/v9/guilds/<guild_id>/members/@me   {"nick": "..."}
   *
   *  Preferred over the DOM walk in setServerNickname() because it:
   *    - doesn't care what Discord's markup looks like this week
   *      (the DOM path broke silently whenever they reshuffled the
   *      guild-header popout or the profile modal), and
   *    - works no matter which guild/channel the tab is viewing --
   *      the DOM path can only rename you in the guild on screen.
   *
   *  Requires the auth token, which we only have after Discord has made
   *  at least one authenticated request in this tab. Callers should fall
   *  back to the DOM path when this throws.
   */
  async function setServerNicknameViaApi(guildId, nickname) {
    if (!guildId) throw new Error("no guild_id in action");
    // An action can land before Discord has made its first authenticated
    // request in a freshly-loaded tab. Give the header hooks a moment to
    // catch one rather than burning the action -- actions aren't retried.
    let token = getAuthToken();
    for (let i = 0; i < 20 && !token; i++) {
      await sleep(250);
      token = getAuthToken();
    }
    if (!token) throw new Error("no Discord auth token captured yet");

    const desired = (nickname || "").trim();
    log(
      "setServerNicknameViaApi: guild=" + guildId,
      JSON.stringify(desired)
    );

    const headers = {
      authorization: token,
      "content-type": "application/json",
      accept: "*/*",
    };
    // Discord fingerprints its own client with x-super-properties (and
    // sends the user's locale alongside). Some write endpoints get
    // stricter treatment without them, so replay whatever the page world
    // captured off a real request rather than fabricating values.
    const superProps = typeof usw !== "undefined" ? usw.__bnet_super_props : null;
    if (superProps) headers["x-super-properties"] = superProps;
    const locale = typeof usw !== "undefined" ? usw.__bnet_locale : null;
    if (locale) headers["x-discord-locale"] = locale;

    const res = await fetch("/api/v9/guilds/" + guildId + "/members/@me", {
      method: "PATCH",
      credentials: "include",
      headers,
      // "" clears the nickname (falls back to display name) -- same as
      // what the modal's Reset button sends.
      body: JSON.stringify({ nick: desired }),
    });

    if (!res.ok) {
      const detail = await res.text().catch(() => "");
      throw new Error(
        "PATCH members/@me -> " + res.status + " " + detail.slice(0, 200)
      );
    }

    // 200 carries the updated member object. VERIFY the value actually
    // landed -- do not infer success from the status code.
    //
    // Discord will happily 200 a nickname change it then does not apply:
    // AutoMod name filters accept the write and revert it, and a quarantined
    // member (flags bit 7) has every name change silently dropped. This code
    // used to only *log* the returned nick while still acking success, so a
    // rejected rename was indistinguishable from a successful one -- the
    // action reported OK to bnetswitch and the name never moved. That is the
    // entire reason this failed invisibly, so the comparison below is the
    // load-bearing part of this function.
    const member = await res.json().catch(() => null);
    if (!member || typeof member.nick === "undefined") {
      throw new Error(
        "PATCH members/@me -> " + res.status +
          " but the response carried no `nick` field"
      );
    }

    // Discord trims surrounding whitespace, so compare on the same footing.
    const applied = (member.nick || "").trim();
    if (applied !== desired) {
      // Surface the known silent-revert cause explicitly; "AutoMod ate it"
      // is not something you would ever guess from a 200.
      const AUTOMOD_QUARANTINED_USERNAME = 1 << 7;
      const quarantined =
        typeof member.flags === "number" &&
        (member.flags & AUTOMOD_QUARANTINED_USERNAME) !== 0;
      throw new Error(
        "Discord accepted the request (" + res.status + ") but kept nick=" +
          JSON.stringify(member.nick) + " instead of " + JSON.stringify(desired) +
          (quarantined
            ? " -- member is AUTOMOD_QUARANTINED_USERNAME, so this guild's " +
              "AutoMod is blocking the name"
            : " -- rejected by a guild name filter, or you lack Change Nickname here")
      );
    }

    log("nickname set via API; Discord confirms nick=" + JSON.stringify(applied));
    return applied;
  }

  async function setServerNickname(nickname) {
    log("setServerNickname (DOM fallback):", JSON.stringify(nickname));

    const dropdown = document.querySelector('[aria-label*="server actions"]');
    if (!dropdown) throw new Error("server-actions dropdown not found");

    try {
      dropdown.click();
      await sleep(150);

      // The menu item's id has changed over time
      // ("...change-nickname" -> "...edit-server-profile"), so fall back
      // to matching the visible label of any menu item.
      let editProfile =
        document.getElementById("guild-header-popout-change-nickname") ||
        document.getElementById("guild-header-popout-edit-server-profile");
      if (!editProfile) {
        editProfile = Array.from(
          document.querySelectorAll('[role="menuitem"]')
        ).find((el) =>
          /nickname|server profile/i.test((el.textContent || "").trim())
        );
      }
      if (!editProfile) {
        const items = Array.from(document.querySelectorAll('[role="menuitem"]'))
          .map((el) => (el.textContent || "").trim())
          .filter(Boolean);
        document.body.click();
        throw new Error(
          '"Edit Server Profile" menu item not found (menu items seen: ' +
            (items.length ? items.join(" / ") : "none") +
            ")"
        );
      }
      editProfile.click();

      let input = null;
      for (let i = 0; i < 30; i++) {
        await sleep(100);
        input = findNicknameInput();
        if (input) break;
      }
      if (!input) throw new Error("nickname input never appeared");

      // Short-circuit: the nickname is already set to the desired value.
      // Setting the input to the same value won't trigger React's change
      // detection -- Discord's "Save Changes" bar won't appear. Detect
      // and skip cleanly.
      const desired = (nickname || "").trim();
      const current = (input.value || "").trim();
      if (current === desired) {
        log("nickname already set to", JSON.stringify(desired), "-- no-op, closing modal");
        return; // fall through to finally -> closeAnyModal
      }

      input.focus();
      setReactInputValue(input, desired);
      await sleep(600);

      const targetText = desired.length > 0 ? "Save Changes" : "Reset";
      let button = null;
      for (let i = 0; i < 20; i++) {
        button = Array.from(document.querySelectorAll("button")).find(
          (b) => (b.textContent || "").trim() === targetText
        );
        if (button) break;
        await sleep(100);
      }
      if (!button) {
        // The save bar never appeared even after typing. This usually
        // means Discord didn't register the value change. Throw with
        // diagnostics so the user knows what to investigate.
        throw new Error(
          `"${targetText}" button not found after 2s ` +
            `(current="${current}", desired="${desired}")`
        );
      }
      button.click();

      await sleep(800);
    } finally {
      // ALWAYS close the modal, whether we succeeded, no-op'd, or
      // threw. Otherwise the Discord modal stays open and blocks the
      // user from interacting with other channels / messages.
      closeAnyModal();
    }
  }

  // ============================================================================
  // Bootstrap
  //
  // Most of the work happens in handleGatewayMessage which is wired up by
  // patchWebSocket() above (already running). The only post-DOM work is
  // setting up the action poller and voice status reporter.
  // ============================================================================

  // ============================================================================
  // SSE (Server-Sent Events) connection for push-based action delivery.
  //
  // Replaces the 2-second polling of GET /actions. The server holds the
  // connection open and pushes events as they occur:
  //   - "action" events: actions to execute (join VC, set nickname, etc.)
  //   - "boot" events: server restart detection (triggers re-backfill)
  //
  // Falls back to HTTP polling if EventSource isn't available or the
  // connection fails repeatedly (bnetswitch not running).
  // ============================================================================
  let sseRetryCount = 0;
  const SSE_MAX_RETRY_DELAY_MS = 30000;
  const SSE_BASE_RETRY_DELAY_MS = 1000;
  // Server sends a `ping` event ~every 15s. If we hear nothing at all for
  // this long, the connection is presumed dead (e.g. a half-open socket
  // after a system suspend, which often never fires `onerror`) and we force
  // a reconnect.
  const SSE_HEARTBEAT_TIMEOUT_MS = 45000;
  // How often to re-probe native EventSource while a fallback is healthy.
  // Only a user granting Local Network Access can change the answer, so
  // this is deliberately slow -- each probe costs nothing but noise.
  const NATIVE_REPROBE_MS = 10 * 60 * 1000;
  let sseSource = null;
  let sseReconnectTimer = null;
  let lastSseActivityAt = 0;

  function noteSseActivity() {
    lastSseActivityAt = Date.now();
  }

  /** Single handler for server events, shared by the native EventSource and
   *  the GM streaming transport so both paths behave identically. */
  function handleServerEvent(type, data) {
    noteSseActivity();
    if (type === "ping") return;
    if (type === "action") {
      try {
        executeAction(JSON.parse(data));
      } catch (e) {
        warn("action parse/execute error:", e.message);
      }
      return;
    }
    if (type === "boot") {
      try {
        noteBootId(JSON.parse(data).boot_id);
      } catch (e) {
        warn("boot event error:", e.message);
      }
    }
  }

  function clearSseReconnectTimer() {
    if (sseReconnectTimer) {
      clearTimeout(sseReconnectTimer);
      sseReconnectTimer = null;
    }
  }

  function closeSse() {
    if (sseSource) {
      try { sseSource.close(); } catch (e) { /* ignore */ }
      sseSource = null;
    }
  }

  // Reconnect SSE with capped exponential backoff + jitter. HTTP polling runs
  // as a TEMPORARY bridge in the meantime and is torn down once SSE is back
  // (in onopen) -- we never permanently downgrade to polling anymore.
  function scheduleSseReconnect() {
    clearSseReconnectTimer();
    // Bring up (or keep) a fallback so actions keep flowing regardless of
    // what the native connection does.
    enableFallbackTransport();

    // If a fallback is carrying traffic there's nothing to gain from
    // retrying EventSource on a fast timer: Local Network Access permission
    // only changes through an explicit user grant, never spontaneously. So
    // re-probe the native path slowly, and only hammer it when we have no
    // working transport at all.
    const base = fallbackHealthy()
      ? NATIVE_REPROBE_MS
      : Math.min(
          SSE_MAX_RETRY_DELAY_MS,
          SSE_BASE_RETRY_DELAY_MS * Math.pow(2, Math.min(sseRetryCount, 5))
        );
    const delay = base * (0.5 + Math.random() * 0.5);
    sseReconnectTimer = setTimeout(connectSSE, delay);
  }

  function connectSSE() {
    clearSseReconnectTimer();
    closeSse();
    const url = `${BNETSWITCH_HOST}/events?token=${encodeURIComponent(BNETSWITCH_TOKEN)}&session=${encodeURIComponent(SESSION_ID)}`;

    // EventSource from discord.com (HTTPS) to http://127.0.0.1 may be
    // blocked by mixed-content policy in some browsers. We try it; if
    // it fails, we keep retrying with backoff while HTTP polling (via
    // GM_xmlhttpRequest, which bypasses CORS + mixed-content) bridges.
    try {
      sseSource = new EventSource(url);
    } catch (e) {
      warn("EventSource constructor failed:", e.message, "-- polling + retrying SSE");
      sseRetryCount++;
      scheduleSseReconnect();
      return;
    }

    noteSseActivity();

    sseSource.addEventListener("action", (e) => handleServerEvent("action", e.data));
    sseSource.addEventListener("ping", () => handleServerEvent("ping", ""));
    sseSource.addEventListener("boot", (e) => handleServerEvent("boot", e.data));

    sseSource.onopen = () => {
      log("SSE connected to bnetswitch (native EventSource)");
      sseRetryCount = 0;
      noteSseActivity();
      // Native SSE is carrying actions; tear down the fallback bridge.
      disableFallbackTransport();
      // Re-assert leadership/liveness immediately on (re)connect.
      registerSession();
    };

    sseSource.onerror = () => {
      // Don't permanently downgrade. Replace the (possibly stuck/half-open)
      // source and reconnect with backoff; polling bridges the gap.
      sseRetryCount++;
      closeSse();
      scheduleSseReconnect();
    };
  }

  // Liveness watchdog: if the SSE source exists but has gone silent past the
  // heartbeat timeout, the socket is almost certainly half-open (typical
  // after a suspend/resume). Force a fresh connection.
  function sseHeartbeatWatchdog() {
    if (Date.now() - lastSseActivityAt <= SSE_HEARTBEAT_TIMEOUT_MS) return;
    if (sseSource) {
      warn("SSE silent >" + SSE_HEARTBEAT_TIMEOUT_MS + "ms; forcing reconnect");
      sseRetryCount = 0; // resume case -- reconnect promptly
      connectSSE();
      return;
    }
    // The stream transport can go silent the same way a native SSE socket
    // can -- half-open after a suspend, never firing an error -- so it needs
    // an external nudge.
    //
    // The long-poll deliberately does NOT get one: every one of its requests
    // has a hard timeout, so it cannot wedge, and it already backs off on
    // its own. Rebuilding it here would reset that backoff every 15s and
    // turn "bnetswitch is down" into thousands of requests a day, which is
    // the exact failure mode this whole transport rewrite exists to avoid.
    if (streamActive()) {
      warn("stream transport silent >" + SSE_HEARTBEAT_TIMEOUT_MS + "ms; rebuilding");
      disableFallbackTransport();
      enableFallbackTransport();
    }
  }

  // Ensure the bridge is live after a resume / network change / tab focus.
  function ensureConnected(reason) {
    debug("ensureConnected:", reason);
    registerSession();
    const stale = !sseSource ||
      sseSource.readyState === 2 /* CLOSED */ ||
      Date.now() - lastSseActivityAt > SSE_HEARTBEAT_TIMEOUT_MS;
    if (stale) {
      sseRetryCount = 0;
      connectSSE();
    }
  }

  // ==========================================================================
  // Fallback transports (used when native EventSource can't connect)
  //
  // Firefox 153+ enforces Local Network Access permission, so an EventSource
  // from https://discord.com to http://127.0.0.1 is refused before it is
  // even attempted:
  //
  //   Local Network Access permission required: top-level site
  //   "https://discord.com" ... target "http://127.0.0.1:7172/events"
  //   via fetch. Secure context: True
  //
  // Only GM_xmlhttpRequest is exempt, because it runs in the Tampermonkey
  // background page under `@connect 127.0.0.1`. That brings a hard
  // constraint: Tampermonkey keeps a record per GM_xmlhttpRequest and does
  // not reliably free completed ones, so cost scales with REQUEST COUNT.
  // The old 2s poll of /actions issued ~43k requests/day and grew the shared
  // Firefox WebExtensions process to 8 GB in three days.
  //
  // Both tiers below exist to minimise request count:
  //
  //   1. stream   -- ONE request held open for the whole session, reading
  //                  the same SSE stream native EventSource would have.
  //   2. longpoll -- one request per 25s (or per action), ~12x fewer than
  //                  the old poll. Used only if tier 1 is unavailable.
  //
  // There is deliberately no short-poll tier any more.
  // ==========================================================================

  // How long to wait for tier 1 to produce a readable stream before deciding
  // this Tampermonkey build doesn't support `responseType: "stream"`.
  const STREAM_PROBE_MS = 5000;
  let streamSupported = null; // null = untested, false = known unsupported
  let streamHandle = null;
  let streamProbeTimer = null;
  let streamReading = false;

  function streamActive() {
    return !!streamHandle;
  }

  /** Tier 1: consume /events through a single streaming GM_xmlhttpRequest.
   *  `responseType: "stream"` yields a ReadableStream on the response. The
   *  request never "completes" (the SSE stream stays open), so the body is
   *  delivered at onloadstart rather than onload. Returns false if we can
   *  tell up front that this won't work. */
  function startStreamTransport() {
    if (streamHandle) return true;
    if (typeof GM_xmlhttpRequest !== "function") return false;

    const url =
      BNETSWITCH_HOST +
      "/events?token=" + encodeURIComponent(BNETSWITCH_TOKEN) +
      "&session=" + encodeURIComponent(SESSION_ID);

    const consume = (resp) => {
      const body = resp && resp.response;
      if (streamReading || !body || typeof body.getReader !== "function") return;
      streamReading = true;
      streamSupported = true;
      if (streamProbeTimer) {
        clearTimeout(streamProbeTimer);
        streamProbeTimer = null;
      }
      log("connected to bnetswitch (GM stream transport)");
      noteSseActivity();
      readSseStream(body)
        .catch((e) => debug("stream ended:", e && e.message))
        .then(() => {
          // Stream closed (server restart, suspend, abort). Rebuild.
          if (!streamHandle) return;
          stopStreamTransport();
          scheduleSseReconnect();
        });
    };

    const fail = () => {
      if (!streamHandle) return;
      stopStreamTransport();
      scheduleSseReconnect();
    };

    try {
      streamHandle = GM_xmlhttpRequest({
        method: "GET",
        url,
        responseType: "stream",
        headers: { Accept: "text/event-stream" },
        onloadstart: consume,
        onprogress: consume, // some builds surface the body here first
        onload: fail,
        onerror: fail,
        ontimeout: fail,
      });
    } catch (e) {
      warn("GM stream transport unavailable:", e && e.message);
      streamSupported = false;
      streamHandle = null;
      return false;
    }

    // If no ReadableStream shows up in time, this TM build doesn't support
    // streaming. Downgrade permanently to tier 2.
    streamProbeTimer = setTimeout(() => {
      streamProbeTimer = null;
      if (streamReading) return;
      streamSupported = false;
      log("GM stream transport unsupported here; using long-poll");
      stopStreamTransport();
      startLongPollTransport();
    }, STREAM_PROBE_MS);

    return true;
  }

  function stopStreamTransport() {
    if (streamProbeTimer) {
      clearTimeout(streamProbeTimer);
      streamProbeTimer = null;
    }
    if (streamHandle) {
      try { streamHandle.abort(); } catch (_) { /* ignore */ }
      streamHandle = null;
    }
    streamReading = false;
  }

  /** Minimal SSE frame reader over a ReadableStream, matching what
   *  EventSource does: accumulate until a blank line, then dispatch. */
  async function readSseStream(stream) {
    const reader = stream.getReader();
    const decoder = new TextDecoder();
    let buf = "";
    // A CR at the very end of a chunk is ambiguous: it may be a bare-CR line
    // terminator, or the first half of a CRLF whose LF lands in the next
    // chunk. Hold it back until we can tell, otherwise CRLF would normalise
    // to two line breaks and split a frame in the wrong place.
    let pendingCR = false;
    for (;;) {
      const { value, done } = await reader.read();
      if (done) break;
      noteSseActivity();
      let chunk =
        typeof value === "string"
          ? value
          : decoder.decode(value, { stream: true });
      if (pendingCR) {
        chunk = "\r" + chunk;
        pendingCR = false;
      }
      if (chunk.endsWith("\r")) {
        pendingCR = true;
        chunk = chunk.slice(0, -1);
      }
      // SSE permits LF, CRLF or bare CR as terminators. Normalise to LF so a
      // single "\n\n" scan finds every frame boundary.
      buf += chunk.replace(/\r\n?/g, "\n");
      drain();
    }

    // At EOF a held-back CR can no longer be the front half of a CRLF, so
    // it was a bare-CR terminator: resolve it and flush any final frame.
    if (pendingCR) {
      buf += "\n";
      drain();
    }

    function drain() {
      let idx;
      while ((idx = buf.indexOf("\n\n")) !== -1) {
        dispatchSseFrame(buf.slice(0, idx));
        buf = buf.slice(idx + 2);
      }
      // Safety valve: never let a server that emits no frame boundary grow
      // this buffer without bound (that would just move the leak in-page).
      if (buf.length > 1 << 20) buf = "";
    }
  }

  function dispatchSseFrame(frame) {
    let event = "message";
    const data = [];
    for (const raw of frame.split("\n")) {
      const line = raw.endsWith("\r") ? raw.slice(0, -1) : raw;
      if (!line || line.startsWith(":")) continue; // blank or comment
      const colon = line.indexOf(":");
      const field = colon === -1 ? line : line.slice(0, colon);
      let val = colon === -1 ? "" : line.slice(colon + 1);
      if (val.startsWith(" ")) val = val.slice(1);
      if (field === "event") event = val;
      else if (field === "data") data.push(val);
    }
    if (data.length) handleServerEvent(event, data.join("\n"));
  }

  // -------------------------------------------------------------------------
  // Tier 2: long-poll
  // -------------------------------------------------------------------------
  const LONG_POLL_WAIT_MS = 25000;
  const LONG_POLL_MIN_BACKOFF_MS = 2000;
  const LONG_POLL_MAX_BACKOFF_MS = 30000;
  let longPollActive = false;
  // Incremented on every stop so an in-flight loop that is mid-await knows
  // it has been superseded and exits instead of racing a newer loop.
  let longPollGen = 0;

  function startLongPollTransport() {
    if (longPollActive) return;
    longPollActive = true;
    log("using long-poll transport (" + LONG_POLL_WAIT_MS + "ms holds)");
    longPollLoop(++longPollGen);
  }

  function stopLongPollTransport() {
    if (!longPollActive) return;
    longPollActive = false;
    longPollGen++;
  }

  async function longPollLoop(gen) {
    let backoff = LONG_POLL_MIN_BACKOFF_MS;
    while (longPollActive && gen === longPollGen) {
      try {
        const res = await bnetRequest(
          "GET",
          "/actions/long?wait_ms=" + LONG_POLL_WAIT_MS,
          null,
          // Must outlast the server-side hold, or every poll would abort as
          // a timeout and we'd be back to a fast retry loop.
          LONG_POLL_WAIT_MS + 10000
        );
        // Being superseded means STOP LOOPING -- it does not mean throw this
        // response away. The server drains the action queue to build it, so
        // whatever arrived here exists nowhere else; discarding it lost the
        // action outright (bnetswitch now reports these as "delivered but
        // never confirmed"). Apply first, exit after.
        const superseded = !longPollActive || gen !== longPollGen;
        if (!superseded) {
          noteSseActivity();
          backoff = LONG_POLL_MIN_BACKOFF_MS;
        }
        await applyServerSnapshot(res);
        if (superseded) return;
      } catch (e) {
        if (!longPollActive || gen !== longPollGen) return;
        // bnetswitch is down or restarting. Back off exponentially: a dead
        // server must not turn the long-poll into a fast retry loop, which
        // is exactly the request-count problem this design avoids.
        await sleep(backoff);
        backoff = Math.min(backoff * 2, LONG_POLL_MAX_BACKOFF_MS);
      }
    }
  }

  // -------------------------------------------------------------------------
  // Transport selection
  // -------------------------------------------------------------------------
  function enableFallbackTransport() {
    if (streamActive() || longPollActive) return; // one is enough
    if (streamSupported === false) {
      startLongPollTransport();
      return;
    }
    if (!startStreamTransport()) startLongPollTransport();
  }

  function disableFallbackTransport() {
    stopStreamTransport();
    stopLongPollTransport();
  }

  function fallbackHealthy() {
    return streamReading || longPollActive;
  }

  function start() {
    log(`bnetswitch LFG bridge starting (v${USERSCRIPT_VERSION}, SSE push + gateway tap)`);
    log("server:", BNETSWITCH_HOST);
    log("watched channels:", WATCHED_CHANNEL_IDS.join(", ") || "all");
    recoverCurrentUser();
    scheduleRoster();

    // Primary action delivery via SSE (push, ~0 latency).
    connectSSE();

    // Liveness watchdog: catches half-open SSE sockets (typically left behind
    // by a system suspend) that never fire `onerror`.
    setInterval(sseHeartbeatWatchdog, 15000);

    // Resume detector: a frozen process means setInterval stops firing during
    // suspend, so a wall-clock gap far larger than the interval means we just
    // resumed. Sockets are stale -- rebuild the connection and refresh LFG.
    let __bnet_last_tick = Date.now();
    const TICK_INTERVAL_MS = 10000;
    setInterval(() => {
      const now = Date.now();
      const gap = now - __bnet_last_tick;
      __bnet_last_tick = now;
      if (gap > TICK_INTERVAL_MS * 2) {
        log("resume detected (gap " + Math.round(gap / 1000) + "s); reconnecting");
        ensureConnected("resume");
        scheduleBackfill();
      }
    }, TICK_INTERVAL_MS);

    // Network came back (Wi-Fi reconnect, VPN flap, etc.).
    window.addEventListener("online", () => ensureConnected("online"));

    // Voice status: push-based (us -> server). The 30s tick only decides
    // whether anything is worth sending; reportVoiceStatus itself skips
    // unchanged payloads, so a quiet session issues no requests at all.
    setInterval(reportVoiceStatus, 30000);

    // Boot-id detection rides on the SSE "boot" event and on every
    // long-poll response -- no dedicated /health poll any more.

    // Session registration: every transport registers the session for us
    // (/events via its query params, /actions/long via the X-Bnet-Session
    // header). One explicit register at boot gives immediate leader
    // election before the first transport is up.
    registerSession();
    // On tab focus: promote this session AND make sure the bridge is live
    // (the tab may have been hidden through a suspend that killed the socket).
    document.addEventListener("visibilitychange", () => {
      if (document.visibilityState === "visible") ensureConnected("visible");
    });

    // Ctrl/Cmd+click a voice-channel member -> copy their server tag.
    // Capture phase so we can pre-empt Discord's own ctrl+click handling.
    document.addEventListener("click", onVoiceUserCtrlClick, true);
    log("name copy: ctrl/cmd+click a voice member to copy their displayed name");

    // Ctrl+G -> jump to the latest message in the LFG channel.
    document.addEventListener("keydown", onHotkey, true);
    log("hotkey: Ctrl+G jumps to the latest LFG message");
  }

  async function registerSession() {
    try {
      const res = await bnetRequest("POST", "/register", {
        session_id: SESSION_ID,
        user_agent: navigator.userAgent || "",
      });
      noteSessionRole(res);
    } catch (e) {
      debug("register failed:", e.message);
    }
  }

  // Wait for DOM to be interactable before setting up the action poller.
  // The gateway tap is already running -- it doesn't need DOM at all.
  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", start);
  } else {
    start();
  }
})();
