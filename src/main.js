import { Channel, invoke } from '@tauri-apps/api/core';
import appIcon from '../assets/icon.svg';
import { SpeechSentences } from './speech-sentences.js';
import './style.css';

const elements = Object.fromEntries([...document.querySelectorAll('[id]')].map(element => [element.id, element]));
const el = id => elements[id];
const windows = navigator.userAgent.includes('Windows');
if (windows) {
  document.documentElement.dataset.platform = 'windows';
  for (const id of ['toggle-sidebar', 'new-chat', 'open-palette', 'open-settings']) {
    el(id).title = el(id).title.replace('⇧⌘', 'Ctrl+Shift+').replace('⌘', 'Ctrl+');
  }
  el('open-palette').querySelector('kbd').textContent = 'Ctrl+Shift+P';
}
const state = {
  settings: null,
  keySource: 'missing',
  connection: 'unverified',
  speechReady: false,
  sileroSupported: false,
  sileroReady: false,
  installing: null,
  setupStatus: '',
  savingSettings: false,
  activeId: null,
  chats: [],
  creatingChat: false,
  get activeChat() { return this.chats.find(chat => chat.id === this.activeId); },
  get session() { return this.activeId; },
  get messages() { return this.activeChat?.messages ?? []; },
  sending: false,
  reply: null,
  live: null,
  recording: 'idle',
  speaking: null,
};
const barHeights = [5, 8, 6, 12, 17, 11, 20, 12, 16, 8, 12, 6, 9, 5];
const wave = el('wave');
barHeights.forEach((height, index) => {
  const bar = document.createElement('i');
  bar.style.setProperty('--bar', height + 'px');
  bar.style.setProperty('--delay', (-index * 0.063) + 's');
  wave.append(bar);
});

function notice(target, message = '', error = false) {
  target.hidden = !message;
  target.textContent = message;
  target.classList.toggle('error', error);
}

function preferredVoice() {
  const { settings, sileroSupported } = state;
  return sileroSupported && settings?.ttsEngine === 'silero'
    ? { engine: 'silero', speaker: settings.sileroVoice }
    : { engine: 'vosk', speaker: settings?.voice };
}

function previewVoice() {
  return state.sileroSupported && el('tts-engine').value === 'silero'
    ? { engine: 'silero', speaker: el('silero-voice').value }
    : { engine: 'vosk', speaker: Number(el('voice').value) };
}

function hasVoice(voice) {
  return voice.engine === 'silero' ? state.sileroReady : state.speechReady;
}

const engineName = { vosk: 'Vosk TTS', silero: 'Silero TTS' };

function updateControls() {
  const { settings, keySource, speechReady, installing, sending, recording, speaking } = state;
  const recordingBusy = recording !== 'idle';
  const { live } = state;
  const voice = preferredVoice();
  const voiceReady = hasVoice(voice);
  const chatBusy = sending || recordingBusy || state.creatingChat || Boolean(live);
  el('send').disabled = !state.session || keySource === 'missing' || chatBusy || !el('draft').value.trim();
  el('draft').readOnly = chatBusy;
  el('new-chat').disabled = !state.session || chatBusy || state.creatingChat;
  el('sidebar-new-chat').disabled = el('new-chat').disabled;
  for (const button of document.querySelectorAll('[data-chat-action], .play-message')) {
    button.disabled = button.matches('.play-message') ? Boolean(live) : chatBusy;
  }
  el('open-settings').disabled = !settings || recordingBusy || Boolean(live);
  el('record').disabled = Boolean(live) || !speechReady || state.creatingChat || sending || ['starting', 'recognizing'].includes(recording);
  const liveButton = el('live-chat');
  liveButton.disabled = live ? ['starting', 'stopping'].includes(live.phase)
    : keySource === 'missing' || !speechReady || !voiceReady || chatBusy || !state.session;
  liveButton.setAttribute('aria-pressed', String(Boolean(live)));
  liveButton.textContent = live ? 'Завершить разговор' : 'Живой разговор';
  liveButton.title = keySource === 'missing' ? 'Добавьте ключ OpenCode Go в настройках' : '';
  const recordButton = el('record');
  const recordLabel = recording === 'recording' ? 'Завершить запись' : 'Записать реплику';
  recordButton.title = recordLabel;
  recordButton.setAttribute('aria-label', recordLabel);
  recordButton.dataset.recording = String(recording === 'recording');
  el('stop-audio').hidden = !speaking;
  el('open-setup').hidden = !settings || (speechReady && voiceReady) || Boolean(installing);
  el('composer-setup').hidden = el('open-setup').hidden;
  el('local-dot').classList.toggle('ready', speechReady && voiceReady);
  el('local-label').textContent = 'GigaAM RU · ' + engineName[voice.engine]
    + (speechReady && voiceReady ? ' · локально' : '');
  el('install').hidden = speechReady;
  el('install').disabled = Boolean(installing);
  el('install-silero').hidden = state.sileroReady;
  el('install-silero').disabled = Boolean(installing);
  el('voice-preview').disabled = !hasVoice(previewVoice()) || recordingBusy || sending || state.savingSettings;
  el('save-settings').disabled = state.savingSettings || Boolean(installing);
  for (const id of ['model', 'topic', 'prompt', 'tts-engine', 'voice', 'silero-voice', 'auto-speak']) {
    el(id).disabled = state.savingSettings;
  }
  el('check-go').disabled = keySource === 'missing' || checkingKey;
  el('clear-key').hidden = keySource !== 'keychain';
  el('save-key').disabled = !el('key').value.trim() || savingKey;
  el('compose-hint').textContent = keySource === 'missing'
    ? 'Добавьте API-ключ в настройках, чтобы отправлять сообщения.'
    : 'Enter — отправить · Shift+Enter — новая строка';

  const liveStatus = live && (live.phase === 'active'
    ? live.talking ? 'live_talking' : live.pending ? 'live_recognizing' : 'live_listening'
    : live.phase);
  const voiceStatus = recording !== 'idle' ? recording
    : speaking?.phase === 'playing' ? 'playing'
    : liveStatus && liveStatus !== 'live_listening' ? liveStatus
    : speaking?.phase ?? liveStatus ?? 'idle';
  el('voice-panel').dataset.voice = voiceStatus;
  const voiceLabel = ({
    starting: 'Запрашиваем доступ к микрофону…',
    stopping: 'Выключаем микрофон…',
    live_listening: 'Слушаю. Реплика отправится после паузы.',
    live_talking: 'Слушаю вашу реплику…',
    live_recognizing: 'Распознаём вашу реплику…',
    recording: 'Идёт запись · до 30 секунд',
    recognizing: 'GigaAM распознаёт речь…',
    waiting: 'Ожидаем следующую фразу…',
    loading: (engineName[speaking?.voice.engine] ?? engineName[voice.engine]) + ' готовит озвучивание…',
    playing: 'Воспроизводится ответ',
    idle: !settings ? 'Проверяем голосовые модели…'
      : installing ? state.setupStatus
      : !speechReady ? 'Для записи нужны голосовые модели.'
      : voiceReady ? 'Микрофон готов' : 'Установите Silero в настройках звука.',
  })[voiceStatus];

  el('voice-status').textContent = voiceLabel;
  el('compose-voice-status').hidden = voiceStatus === 'idle' && !installing;
  el('compose-voice-status').textContent = recording === 'recording'
    ? 'Запись · ' + el('timer').textContent
    : voiceLabel;
  el('composer-audio').hidden = el('stop-audio').hidden && el('composer-setup').hidden && el('compose-voice-status').hidden;
  el('chat-topic').textContent = settings?.topic || '';
  el('chat-topic').hidden = !settings?.topic;
  const provider = state.connection === 'connected' ? 'OpenCode Go · подключено' : 'OpenCode Go';
  el('chat-model').textContent = settings ? provider + ' · ' + settings.model : provider;
}

let captureStarted = 0;
let captureInterval;
let captureTimeout;
function showRecordingTime() {
  const seconds = Math.min(30, Math.floor((performance.now() - captureStarted) / 1000));
  const time = '00:' + String(seconds).padStart(2, '0');
  el('timer').textContent = time;
  el('compose-voice-status').textContent = 'Запись · ' + time;
}

async function startRecording() {
  stopAudio();
  notice(el('chat-error'));
  el('timer').textContent = '00:00';
  state.recording = 'starting';
  updateControls();
  try {
    await invoke('start_recording');
    state.recording = 'recording';
    captureStarted = performance.now();
    captureInterval = setInterval(async () => {
      showRecordingTime();
      const level = await invoke('microphone_level').catch(() => 0);
      if (state.recording === 'recording') {
        wave.style.setProperty('--wave-scale', Math.min(1.38, 0.55 + level * 4));
      }
    }, 140);
    captureTimeout = setTimeout(finishRecording, 30_000);
  } catch (error) {
    state.recording = 'idle';
    notice(el('chat-error'), String(error), true);
  }
  updateControls();
}

async function finishRecording() {
  if (state.recording !== 'recording') return;
  showRecordingTime();
  clearInterval(captureInterval);
  clearTimeout(captureTimeout);
  state.recording = 'recognizing';
  updateControls();
  try {
    const text = await invoke('stop_recording');
    if (!text) {
      notice(el('chat-error'), 'Речь не распознана. Попробуйте записать реплику ещё раз.', true);
    } else {
      const prefix = el('draft').value.trimEnd();
      el('draft').value = prefix ? prefix + '\n' + text : text;
    }
  } catch (error) {
    notice(el('chat-error'), String(error), true);
  } finally {
    state.recording = 'idle';
    updateControls();
    el('draft').focus();
  }
}

let audioContext;
function unlockAudio() {
  audioContext ??= new AudioContext();
  return audioContext.resume();
}

function resumeLiveMicrophone(live) {
  if (!live || !live.muted || state.live !== live || live.phase !== 'active') return;
  live.muted = false;
  void invoke('set_live_muted', { muted: false }).catch(error => liveFailed(live, error));
}

function stopAudio() {
  const current = state.speaking;
  state.speaking = null;
  if (current) {
    current.queue.length = 0;
    if (current.nativePlayback) {
      void invoke('stop_live_audio', { playback: current.nativePlayback }).catch(() => {});
    } else {
      for (const node of current.nodes) {
        node.onended = null;
        node.stop();
        node.disconnect();
      }
      resumeLiveMicrophone(current.live);
    }
    current.nodes.clear();
  }
  updateControls();
}

let playbackCounter = 0;
function beginSpeech(voice, errorTarget, warm = false, live = null) {
  if (!hasVoice(voice) || state.recording !== 'idle') return null;
  stopAudio();
  const current = {
    voice, errorTarget, queue: [], nodes: new Set(), nextAt: 0,
    phase: 'waiting', synthesizing: false, closed: false, live, decoded: null,
    nativePlayback: live?.duplex ? ++playbackCounter : null, nextClip: 0,
    sentences: new SpeechSentences(),
  };
  state.speaking = current;
  try {
    current.ready = current.nativePlayback ? Promise.resolve() : unlockAudio();
    current.ready.catch(error => speechFailed(current, error));
    if (warm) void invoke('warm_speech', { voice }).catch(() => {});
  } catch (error) {
    speechFailed(current, error);
    return null;
  }
  updateControls();
  return current;
}

function speechFailed(current, error) {
  if (state.speaking !== current) return;
  stopAudio();
  notice(current.errorTarget, String(error), true);
}

function queueSpeech(current, text, final = false) {
  if (!current || state.speaking !== current) return;
  current.queue.push(...current.sentences.push(text, final));
  current.closed = final;
  void pumpSpeech(current);
}

function audioEnded(current, node) {
  current.nodes.delete(node);
  if (state.speaking !== current) return;
  if (current.nodes.size === 0 && current.synthesizing) {
    current.phase = 'loading';
    updateControls();
  }
  void pumpSpeech(current);
}

async function scheduleNativeAudio(current) {
  const clip = ++current.nextClip;
  current.nodes.add(clip);
  const queued = await invoke('queue_live_audio', current.decoded, {
    headers: {
      'x-efir-playback': String(current.nativePlayback),
      'x-efir-clip': String(clip),
    },
  });
  if (!queued) current.nodes.delete(clip);
  return queued;
}

async function pumpSpeech(current) {
  if (state.speaking !== current || current.synthesizing || current.nodes.size >= 2) return;
  if (current.live?.pending || current.live?.talking) return;
  const text = current.decoded ? null : current.queue.shift();
  if (!text && !current.decoded) {
    if (current.nodes.size === 0) {
      if (current.closed) {
        if (current.live) acceptLiveTurn(current.live);
        stopAudio();
      } else if (current.phase !== 'waiting') {
        current.phase = 'waiting';
        updateControls();
      }
    }
    return;
  }
  current.synthesizing = true;
  if (current.nodes.size === 0) {
    current.phase = 'loading';
    updateControls();
  }
  try {
    if (text) {
      const [wav] = await Promise.all([invoke('synthesize', { text, voice: current.voice }), current.ready]);
      if (state.speaking !== current) return;
      const buffer = wav instanceof ArrayBuffer ? wav : Uint8Array.from(wav).buffer;
      current.decoded = current.nativePlayback ? buffer : await audioContext.decodeAudioData(buffer);
    }
    if (state.speaking !== current) return;
    if (current.nativePlayback) {
      if (current.live.pending || current.live.talking) return;
      if (!await scheduleNativeAudio(current) || state.speaking !== current) return;
    } else {
      if (current.live && !current.live.muted) {
        if (current.live.pending || current.live.talking) return;
        const muted = await invoke('set_live_muted', { muted: true });
        if (!muted) {
          if (!current.live.pending) setTimeout(() => void pumpSpeech(current), 50);
          return;
        }
        current.live.muted = true;
        if (state.speaking !== current || current.live.pending) {
          resumeLiveMicrophone(current.live);
          return;
        }
      }

      const node = audioContext.createBufferSource();
      node.buffer = current.decoded;
      node.connect(audioContext.destination);
      node.onended = () => {
        node.disconnect();
        audioEnded(current, node);
      };
      const startAt = Math.max(audioContext.currentTime, current.nextAt);
      node.start(startAt);
      current.nextAt = startAt + current.decoded.duration;
      current.nodes.add(node);
    }
    current.decoded = null;
    if (current.live) acceptLiveTurn(current.live);
    current.phase = 'playing';
    updateControls();
  } catch (error) {
    speechFailed(current, error);
  } finally {
    current.synthesizing = false;
  }
  if (state.speaking === current) void pumpSpeech(current);
}

function play(text, voice, errorTarget = el('chat-error')) {
  const current = beginSpeech(voice, errorTarget, true);
  queueSpeech(current, text, true);
}

function renderMessages(pending = null) {
  const list = el('messages');
  list.replaceChildren();
  let pendingBubble = null;
  const entries = pending ? [...state.messages, { role: 'user', content: pending }, { role: 'pending', content: 'Модель готовит ответ…' }] : state.messages;
  el('empty-chat').hidden = entries.length > 0;
  entries.forEach(({ role, content }) => {
    const message = document.createElement('article');
    const header = document.createElement('div');
    const bubble = document.createElement('p');
    message.className = 'message ' + role;
    header.className = 'message-head';
    header.textContent = role === 'user' ? 'Вы' : 'Эфир';
    bubble.className = 'bubble';
    bubble.textContent = content;
    if (role === 'pending') pendingBubble = bubble;
    if (role === 'assistant' && hasVoice(preferredVoice())) {
      const replay = document.createElement('button');
      replay.type = 'button';
      replay.className = 'button quiet play-message';
      replay.textContent = '▷ Прослушать';
      replay.addEventListener('click', () => void play(content, preferredVoice()));
      header.append(replay);
    }
    message.append(header, bubble);
    list.append(message);
  });
  const scroll = el('chat-scroll');
  scroll.scrollTop = scroll.scrollHeight;
  return pendingBubble;
}

function sendMessage(event) {
  event.preventDefault();
  if (!el('send').disabled) void requestReply(el('draft').value.trim());
}

let nextReply = 0;
async function requestReply(content, live = null) {
  stopAudio();
  const request = { id: state.session + ':' + ++nextReply, live, content, partial: '' };
  state.reply = request;
  state.sending = true;
  notice(el('chat-error'));
  updateControls();
  const pending = renderMessages(content);
  const playback = (live || state.settings.autoSpeak)
    ? beginSpeech(preferredVoice(), el('chat-error'), !live, live)
    : null;
  const message = { role: 'user', content };
  let receiving = true;
  const receive = text => {
    if (!receiving || state.reply !== request || !text) return;
    request.partial += text;
    if (request.partial.trim()) pending.textContent = request.partial;
    const scroll = el('chat-scroll');
    scroll.scrollTop = scroll.scrollHeight;
    queueSpeech(playback, text);
  };
  const deltas = new Channel();
  deltas.onmessage = receive;
  const saveReply = text => {
    const answer = { role: 'assistant', content: text.trim() };
    state.messages.push(message, answer);
    if (live?.input) {
      if (playback && state.speaking === playback) live.provisional = [message, answer];
      else acceptLiveTurn(live);
    }
    if (!live) el('draft').value = '';
  };

  try {
    const recent = state.messages.slice(-12).map(entry => ({
      ...entry,
      content: [...entry.content].slice(0, 12000).join(''),
    }));
    const answer = await invoke('send_message', {
      session: state.session, messages: [...recent, message], deltas, requestId: request.id,
    });
    if (state.reply !== request) return;
    // The command result can arrive while a channel callback is still queued.
    if (answer.startsWith(request.partial)) receive(answer.slice(request.partial.length));
    receiving = false;
    saveReply(answer);
    state.connection = 'connected';
    queueSpeech(playback, '', true);
  } catch (error) {
    receiving = false;
    if (state.reply !== request) return;
    if (request.partial.trim()) saveReply(request.partial);
    if (playback && state.speaking === playback) {
      playback.closed = true;
      void pumpSpeech(playback);
    }
    notice(el('chat-error'), String(error), true);
  } finally {
    if (state.reply === request) {
      state.reply = null;
      state.sending = false;
      renderChats();
      renderMessages();
      updateControls();
      if (!live && !el('settings-dialog').open) el('draft').focus();
    }
  }
}

function cancelLiveReply(live) {
  const request = state.reply;
  if (request?.live === live) {
    state.reply = null;
    state.sending = false;
    void invoke('cancel_reply', { requestId: request.id }).catch(() => {});
  }
  if (state.speaking?.live === live) stopAudio();
}

function acceptLiveTurn(live) {
  live.input = '';
  live.provisional = null;
}

function saveInterruptedReply(live) {
  const request = state.reply;
  if (request?.live === live && request.partial.trim()) {
    state.messages.push(
      { role: 'user', content: request.content },
      { role: 'assistant', content: request.partial.trim() },
    );
  }
}

function receiveLiveEvent(live, event) {
  if (state.live !== live || live.phase === 'stopping') return;
  if (event.type === 'speech_start' || event.type === 'barge_in') {
    live.talking = true;
    live.pending++;
    if (event.type === 'barge_in' && state.speaking?.nativePlayback === event.playback) {
      acceptLiveTurn(live);
      saveInterruptedReply(live);
      cancelLiveReply(live);
      renderChats();
      renderMessages();
    }
  } else if (event.type === 'audio_ended') {
    const current = state.speaking;
    if (current?.nativePlayback === event.playback) audioEnded(current, event.clip);
    return;
  } else if (event.type === 'recognizing') {
    live.talking = false;
  } else if (event.type === 'capture_error') {
    liveFailed(live, event.error);
    return;
  } else if (event.type === 'transcript') {
    live.pending = Math.max(0, live.pending - 1);
    const text = event.text.trim();
    if (text) {
      cancelLiveReply(live);
      if (live.provisional) {
        const [message, answer] = live.provisional;
        if (state.messages.at(-2) === message && state.messages.at(-1) === answer) {
          state.messages.splice(-2);
        }
        live.provisional = null;
      }
      const combined = [live.input, text].filter(Boolean).join(' ');
      live.input = [...combined].slice(0, 12000).join('');
      void requestReply(live.input, live);
      return;
    }
    if (event.error) notice(el('chat-error'), event.error, true);
    if (state.speaking?.live === live) void pumpSpeech(state.speaking);
  }
  updateControls();
}

async function liveFailed(live, error) {
  if (state.live !== live) return;
  await stopLive(live);
  notice(el('chat-error'), String(error), true);
}

async function stopLive(live) {
  live.phase = 'stopping';
  const keepDraft = live.input && !live.provisional;
  if (!live.input) saveInterruptedReply(live);
  cancelLiveReply(live);
  if (keepDraft) {
    el('draft').value = [el('draft').value.trim(), live.input].filter(Boolean).join('\n').slice(0, 12000);
  }
  renderChats();
  renderMessages();
  updateControls();
  try {
    await invoke('stop_live');
  } catch (error) {
    notice(el('chat-error'), String(error), true);
  } finally {
    if (state.live === live) state.live = null;
    updateControls();
  }
}

async function toggleLive() {
  if (el('live-chat').disabled) return;
  if (state.live) {
    await stopLive(state.live);
    return;
  }
  stopAudio();
  notice(el('chat-error'));
  const live = {
    phase: 'starting', talking: false, pending: 0, input: '', provisional: null,
    muted: false, duplex: state.liveDuplex,
  };
  state.live = live;
  updateControls();
  try {
    if (!live.duplex) void unlockAudio().catch(() => {});
    const events = new Channel();
    events.onmessage = event => receiveLiveEvent(live, event);
    await invoke('start_live', { events });
    if (state.live !== live || live.phase !== 'starting') return;
    live.phase = 'active';
    void invoke('warm_speech', { voice: preferredVoice() }).catch(() => {});
  } catch (error) {
    if (state.live === live) state.live = null;
    notice(el('chat-error'), String(error), true);
  }
  updateControls();
}

function chatName(chat) {
  const title = chat.messages[0]?.content.replace(/\s+/g, ' ').trim();
  return title ? [...title].slice(0, 40).join('') : 'Разговор';
}

function renderChats() {
  const tabs = [];
  const links = [];
  for (const chat of state.chats) {
    const active = chat.id === state.session;
    const name = chatName(chat);

    const tab = document.createElement('div');
    tab.className = active ? 'chat-tab active' : 'chat-tab';
    const button = document.createElement('button');
    button.type = 'button';
    button.className = 'tab-label';
    button.dataset.chatAction = '';
    button.title = name;
    if (active) button.setAttribute('aria-current', 'true');
    const icon = document.createElement('img');
    icon.src = appIcon;
    icon.className = 'mini-logo';
    icon.width = 14;
    icon.height = 14;
    icon.alt = '';
    const label = document.createElement('span');
    label.textContent = name;
    button.append(icon, label);
    button.addEventListener('click', () => selectChat(chat.id));

    const close = document.createElement('button');
    close.type = 'button';
    close.className = 'icon-button tab-close';
    close.dataset.chatAction = '';
    close.title = 'Закрыть вкладку';
    close.setAttribute('aria-label', 'Закрыть вкладку «' + name + '»');
    close.textContent = '×';
    close.addEventListener('click', () => void closeChat(chat.id));
    tab.append(button, close);

    const link = document.createElement('button');
    link.type = 'button';
    link.className = active ? 'chat-link active' : 'chat-link';
    link.dataset.chatAction = '';
    link.title = name;
    link.setAttribute('aria-label', name);
    if (active) link.setAttribute('aria-current', 'true');
    const marker = document.createElement('span');
    marker.className = 'space-mark';
    const linkText = document.createElement('span');
    linkText.textContent = name;
    linkText.className = 'sidebar-wide';
    link.append(marker, linkText);
    link.addEventListener('click', () => selectChat(chat.id));

    tabs.push(tab);
    links.push(link);
  }
  el('chat-tabs').replaceChildren(...tabs);
  el('chat-tabs').hidden = !tabs.length;
  el('chat-list').replaceChildren(...links);
  el('chat-tabs').querySelector('.active')?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
}

function selectChat(id) {
  const next = state.chats.find(chat => chat.id === id);
  if (!next || state.live || state.sending || state.recording !== 'idle') return;
  if (state.activeChat === next) return;
  if (state.activeChat) state.activeChat.draft = el('draft').value;
  stopAudio();
  state.activeId = id;
  el('draft').value = next.draft;
  el('timer').textContent = '00:00';
  notice(el('chat-error'));
  renderChats();
  renderMessages();
  updateControls();
  el('draft').focus();
}

async function newChat(replaceId = null) {
  if (el('new-chat').disabled) return;
  state.creatingChat = true;
  updateControls();
  try {
    const id = await invoke('new_session');
    state.chats.push({ id, draft: '', messages: [] });
    selectChat(id);
    if (replaceId) {
      state.chats = state.chats.filter(chat => chat.id !== replaceId);
      renderChats();
    }
  } catch (error) {
    notice(el('chat-error'), String(error), true);
  } finally {
    state.creatingChat = false;
    updateControls();
  }
}

async function closeChat(id) {
  if (el('new-chat').disabled) return;
  if (state.chats.length === 1) {
    await newChat(id);
    return;
  }
  const position = state.chats.findIndex(chat => chat.id === id);
  if (state.session === id) {
    const adjacent = state.chats[position + 1] ?? state.chats[position - 1];
    selectChat(adjacent.id);
  }
  state.chats = state.chats.filter(chat => chat.id !== id);
  renderChats();
  updateControls();
}

const dialog = el('settings-dialog');
let checkingKey = false;
let savingKey = false;
let modelListLoaded = false;

function describeKey() {
  el('key-source').textContent = ({
    keychain: 'Используется ключ, сохранённый в системе.',
    environment: 'Ключ загружен из переменной окружения.',
    file: 'Ключ загружен из .env.',
    missing: 'Добавьте ключ здесь или укажите OPENCODE_GO_API_KEY в .env.',
  })[state.keySource];
}

let settingsSection = 'connection';
let settingsVisit = 0;
function showSettingsSection(section, focus = false) {
  settingsSection = section;
  const tabs = el('settings-tabs').querySelectorAll('[data-section]');
  for (const tab of tabs) {
    const selected = tab.dataset.section === section;
    tab.setAttribute('aria-selected', String(selected));
    tab.tabIndex = selected ? 0 : -1;
    el(tab.getAttribute('aria-controls')).hidden = !selected;
    if (selected && focus) tab.focus();
  }
  el('settings-form').scrollTop = 0;
  if (section === 'topic' && !modelListLoaded) void refreshModels();
}

function openSettings(section = settingsSection) {
  const settings = state.settings;
  if (el('open-settings').disabled || dialog.open || !settings) return;
  el('model').value = settings.model;
  el('topic').value = settings.topic;
  el('prompt').value = settings.prompt;
  el('tts-engine').value = state.sileroSupported ? settings.ttsEngine : 'vosk';
  el('voice').value = settings.voice;
  el('silero-voice').value = settings.sileroVoice;
  el('auto-speak').checked = settings.autoSpeak;
  el('key').value = '';
  describeKey();
  notice(el('settings-error'));
  updateVoiceSettings();
  settingsVisit++;
  dialog.showModal();
  showSettingsSection(section, true);
  updateControls();
}

function updateVoiceSettings() {
  const silero = previewVoice().engine === 'silero';
  el('tts-engine-row').hidden = !state.sileroSupported;
  el('voice').hidden = silero;
  el('silero-voice').hidden = !silero;
  el('voice-label').htmlFor = silero ? 'silero-voice' : 'voice';
  el('silero-install-row').hidden = !silero;
}

function voiceSettingStatus(kind) {
  if (kind === 'silero') {
    return state.sileroReady
      ? 'Установлен. Работает локально.'
      : 'Скачает модель на 148 МБ и библиотеки Python.';
  }
  return state.speechReady
    ? 'Установлены. Распознавание и озвучивание работают локально.'
    : 'При первой установке потребуется скачать около 1 ГБ.';
}

async function saveSettings(event) {
  event.preventDefault();
  if (state.savingSettings || state.installing) return;
  const settings = {
    model: el('model').value.trim().replace(/^opencode-go\//, ''),
    topic: el('topic').value.trim(),
    prompt: el('prompt').value.trim(),
    voice: Number(el('voice').value),
    ttsEngine: previewVoice().engine,
    sileroVoice: el('silero-voice').value,
    autoSpeak: el('auto-speak').checked,
  };
  if (!settings.model) {
    showSettingsSection('topic');
    notice(el('settings-error'), 'Укажите ID модели OpenCode Go.', true);
    el('model').focus();
    return;
  }
  const visit = settingsVisit;
  state.savingSettings = true;
  updateControls();
  try {
    if (settings.ttsEngine === 'silero' && !state.sileroReady) {
      showSettingsSection('speech');
      if (!await installSpeech('silero') || !dialog.open || settingsVisit !== visit) return;
    }
    const previousVoice = preferredVoice();
    await invoke('save_settings', { settings });
    state.settings = settings;
    const voice = preferredVoice();
    if (hasVoice(voice) && (voice.engine !== previousVoice.engine || voice.speaker !== previousVoice.speaker)) {
      void invoke('warm_speech', { voice }).catch(() => {});
    }
    if (dialog.open && settingsVisit === visit) dialog.close();
    if (!state.sending) renderMessages();
  } catch (error) {
    notice(el('settings-error'), String(error), true);
  } finally {
    state.savingSettings = false;
    updateControls();
  }
}

async function saveKey(key) {
  savingKey = true;
  el('clear-key').disabled = true;
  updateControls();
  try {
    state.keySource = await invoke('set_key', { key });
    state.connection = 'unverified';
    el('key').value = '';
    describeKey();
    notice(el('go-check-result'), key ? 'Ключ сохранён.' : 'Сохранённый ключ удалён.');
  } catch (error) {
    notice(el('go-check-result'), String(error), true);
  } finally {
    savingKey = false;
    el('clear-key').disabled = false;
    updateControls();
  }
}

async function checkGo() {
  checkingKey = true;
  notice(el('go-check-result'), 'Проверяем подписку…');
  updateControls();
  try {
    const { usage } = await invoke('check_go');
    state.connection = 'connected';
    const meters = 'За 5 часов ' + usage.rolling.percent + '% · за неделю ' + usage.weekly.percent + '% · за месяц ' + usage.monthly.percent + '%';
    notice(el('go-check-result'), 'OpenCode Go подключён. Использование лимитов. ' + meters + '.');
  } catch (error) {
    state.connection = 'unverified';
    notice(el('go-check-result'), String(error), true);
  } finally {
    checkingKey = false;
    updateControls();
  }
}

async function refreshModels() {
  const button = el('refresh-models');
  if (button.disabled) return;
  button.disabled = true;
  el('model-note').textContent = 'Загружаем список моделей…';
  try {
    const models = await invoke('go_models');
    const options = models.map(({ id, name }) => {
      const option = document.createElement('option');
      option.value = id;
      option.label = name;
      return option;
    });
    el('models').replaceChildren(...options);
    el('model-note').textContent = 'Выберите модель из списка или введите её ID.';
    modelListLoaded = true;
  } catch (error) {
    el('model-note').textContent = String(error) + ' Можно ввести ID модели вручную.';
  } finally {
    button.disabled = false;
  }
}

async function installSpeech(kind) {
  const silero = kind === 'silero';
  const ready = silero ? 'sileroReady' : 'speechReady';
  if (state[ready]) return true;
  if (state.installing) return false;
  state.installing = kind;
  state.setupStatus = 'Подготавливаем голосовые модели…';
  notice(el('settings-error'));
  const status = el(silero ? 'silero-setup-status' : 'setup-status');
  status.textContent = state.setupStatus;
  const bar = el(silero ? 'silero-setup-progress' : 'setup-progress');
  bar.hidden = false;
  bar.removeAttribute('value');
  updateControls();
  const channel = new Channel();
  channel.onmessage = ({ stage, percent }) => {
    const messages = {
      runtime: silero ? 'Устанавливаем библиотеки Silero…' : 'Подготавливаем Python и голосовые библиотеки…',
      gigaam: 'Скачиваем GigaAM v3 RU…',
      vosk: 'Скачиваем Vosk TTS…',
      unpack: 'Распаковываем голоса Vosk…',
      silero: 'Скачиваем Silero TTS…',
      silero_check: 'Проверяем голос Silero…',
      ready: 'Модели установлены.',
    };
    const label = messages[stage] ?? 'Устанавливаем модели…';
    state.setupStatus = percent === null ? label : label + ' ' + percent + '%';
    status.textContent = state.setupStatus;
    if (percent === null) bar.removeAttribute('value');
    else bar.value = percent;
    updateControls();
  };
  try {
    await invoke(silero ? 'setup_silero' : 'setup_speech', { progress: channel });
    state[ready] = true;
    status.textContent = voiceSettingStatus(kind);
    if (!state.sending) renderMessages();
    return true;
  } catch (error) {
    status.textContent = 'Установка остановилась. Её можно запустить снова.';
    notice(dialog.open ? el('settings-error') : el('chat-error'), String(error), true);
    return false;
  } finally {
    bar.hidden = true;
    state.installing = null;
    updateControls();
  }
}

el('live-chat').addEventListener('click', toggleLive);
el('record').addEventListener('click', () => state.recording === 'recording' ? finishRecording() : startRecording());
el('stop-audio').addEventListener('click', stopAudio);
el('composer').addEventListener('submit', sendMessage);
el('draft').addEventListener('input', updateControls);
el('draft').addEventListener('keydown', event => {
  if (event.key === 'Enter' && !event.shiftKey && !event.isComposing) {
    event.preventDefault();
    el('composer').requestSubmit();
  }
});
el('new-chat').addEventListener('click', () => void newChat());
el('sidebar-new-chat').addEventListener('click', () => void newChat());
el('open-settings').addEventListener('click', () => openSettings());
el('open-setup').addEventListener('click', () => openSettings('speech'));
el('composer-setup').addEventListener('click', () => openSettings('speech'));
el('close-settings').addEventListener('click', () => dialog.close());
el('settings-tabs').addEventListener('click', event => {
  const tab = event.target.closest('[data-section]');
  if (tab) showSettingsSection(tab.dataset.section);
});
el('settings-tabs').addEventListener('keydown', event => {
  if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(event.key)) return;
  const tabs = [...el('settings-tabs').querySelectorAll('[data-section]')];
  const index = tabs.findIndex(tab => tab.dataset.section === settingsSection);
  const target = event.key === 'Home' ? 0 : event.key === 'End' ? tabs.length - 1
    : (index + (event.key === 'ArrowDown' ? 1 : -1) + tabs.length) % tabs.length;
  event.preventDefault();
  showSettingsSection(tabs[target].dataset.section, true);
});
el('settings-form').addEventListener('submit', saveSettings);
el('tts-engine').addEventListener('change', () => {
  updateVoiceSettings();
  if (state.speaking?.errorTarget === el('settings-error')) stopAudio();
  updateControls();
});
el('key').addEventListener('input', updateControls);
el('key').addEventListener('keydown', event => {
  if (event.key !== 'Enter') return;
  event.preventDefault();
  if (!el('save-key').disabled) void saveKey(el('key').value);
});
el('save-key').addEventListener('click', () => saveKey(el('key').value));
el('clear-key').addEventListener('click', () => saveKey(null));
el('check-go').addEventListener('click', checkGo);
el('refresh-models').addEventListener('click', refreshModels);
el('voice-preview').addEventListener('click', () => {
  notice(el('settings-error'));
  void play('Здравствуйте! Ты закрыл дверь на замок? А когда мы поедем смотреть старый замок?',
    previewVoice(), el('settings-error'));
});
el('install').addEventListener('click', () => void installSpeech('base'));
el('install-silero').addEventListener('click', () => void installSpeech('silero'));

function toggleSidebar() {
  const folded = el('shell').classList.toggle('sidebar-folded');
  el('toggle-sidebar').setAttribute('aria-expanded', String(!folded));
}
el('toggle-sidebar').addEventListener('click', toggleSidebar);

const palette = el('command-dialog');
const query = el('command-query');
const results = el('command-results');
let commandIndex = 0;
let commandItems = [];

function highlightCommand(index) {
  commandIndex = index;
  const buttons = [...results.querySelectorAll('button')];
  buttons.forEach((button, position) => button.classList.toggle('selected', position === index));
  buttons[index]?.scrollIntoView({ block: 'nearest' });
}

function runCommand(action) {
  palette.close();
  action();
}

function renderCommands() {
  const filter = query.value.trim().toLocaleLowerCase();
  const commands = [
    { label: 'Новый чат', key: '⌘T', run: newChat, disabled: el('new-chat').disabled },
    { label: 'Настройки', key: '⌘,', run: () => openSettings(), disabled: el('open-settings').disabled },
    { label: 'Боковая панель', key: '⌘B', run: toggleSidebar },
    { label: el('live-chat').textContent, run: toggleLive, disabled: el('live-chat').disabled },
    { label: el('record').title, run: () => el('record').click(), disabled: el('record').disabled },
  ];
  const conversations = state.live || state.sending || state.recording !== 'idle' || state.creatingChat ? []
    : state.chats.map(chat => ({ label: chatName(chat), run: () => selectChat(chat.id) }));
  const groups = [['Команды', commands], ['Разговоры', conversations]];
  commandItems = [];
  results.replaceChildren();
  for (const [title, items] of groups) {
    const matches = items.filter(item => !item.disabled && item.label.toLocaleLowerCase().includes(filter));
    if (!matches.length) continue;
    const heading = document.createElement('p');
    heading.className = 'command-group-title';
    heading.textContent = title;
    results.append(heading);
    for (const item of matches) {
      const button = document.createElement('button');
      button.type = 'button';
      button.className = 'command-item';
      button.textContent = item.label;
      if (item.key) {
        const shortcut = document.createElement('kbd');
        shortcut.textContent = windows ? item.key.replace('⌘', 'Ctrl+') : item.key;
        button.append(shortcut);
      }
      button.addEventListener('click', () => runCommand(item.run));
      results.append(button);
      commandItems.push(item);
    }
  }
  if (commandItems.length) {
    highlightCommand(0);
  } else {
    const empty = document.createElement('p');
    empty.className = 'command-none';
    empty.textContent = 'Ничего не найдено';
    results.append(empty);
  }
}

function openPalette() {
  if (dialog.open || palette.open) return;
  query.value = '';
  palette.showModal();
  renderCommands();
  query.focus();
}

el('open-palette').addEventListener('click', openPalette);
el('close-palette').addEventListener('click', () => palette.close());
palette.addEventListener('click', event => {
  if (event.target === palette) palette.close();
});
query.addEventListener('input', renderCommands);
query.addEventListener('keydown', event => {
  if (!commandItems.length) return;
  if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
    event.preventDefault();
    const step = event.key === 'ArrowDown' ? 1 : -1;
    highlightCommand((commandIndex + step + commandItems.length) % commandItems.length);
  } else if (event.key === 'Enter' && !event.isComposing) {
    event.preventDefault();
    runCommand(commandItems[commandIndex].run);
  }
});

document.addEventListener('keydown', event => {
  if (!(windows ? event.ctrlKey && !event.metaKey : event.metaKey && !event.ctrlKey) || event.altKey) return;
  if (event.code === 'KeyP' && event.shiftKey) {
    event.preventDefault();
    if (palette.open) palette.close();
    else openPalette();
    return;
  }
  if (dialog.open || palette.open || event.shiftKey) return;
  const commands = { KeyT: newChat, KeyB: toggleSidebar, Comma: () => openSettings() };
  const action = commands[event.code];
  if (action) {
    event.preventDefault();
    void action();
  }
});

try {
  const [configuration, session] = await Promise.all([invoke('configuration'), invoke('new_session')]);
  Object.assign(state, configuration);
  state.chats.push({ id: session, draft: '', messages: [] });
  state.activeId = session;
  renderChats();
  describeKey();
  el('setup-status').textContent = voiceSettingStatus('base');
  el('silero-setup-status').textContent = voiceSettingStatus('silero');
  if (configuration.autoSetupSpeech && !state.speechReady) void installSpeech('base');
} catch (error) {
  notice(el('chat-error'), String(error), true);
}
updateControls();
