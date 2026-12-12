import { AnimatePresence, motion, useReducedMotion } from "motion/react";
import OptionWheel from "./OptionWheel.jsx";
import clickSound from "./wheel-click.wav?inline";
import { RollingNumber } from "@kitlangton/rolling-number/react";
import "@kitlangton/rolling-number/styles.css";
import RotatingText from "./RotatingText.jsx";
import { useLayoutEffect, useMemo, useRef, useState } from "react";
import { CaretLeft, CaretRight, PencilSimple, Check, Plus, Trash, X } from "@phosphor-icons/react";
import { categories, dateKey, loadEntries, monthDays, parseTime, previewDate, storageKey } from "./calendar.js";

const weekdayNames = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const fullDate = new Intl.DateTimeFormat("en", { weekday: "long", month: "long", day: "numeric" });
const monthName = new Intl.DateTimeFormat("en", { month: "long" });
const pluralEvents = (count) => `${count} ${count === 1 ? "event" : "events"}`;
const colorStyle = (category) => ({ "--event-color": category.color, "--event-tint": category.background });

const hours = Array.from({length: 24}, (_, i) => String(i).padStart(2, "0"));
const minutes = Array.from({length: 60}, (_, i) => String(i).padStart(2, "0"));

function EventEditor({ event, onSave, onClose, onDelete }) {
  const [title, setTitle] = useState(event?.title ?? "");
  const [time, setTime] = useState(event?.time ?? "");
  const [type, setType] = useState(event?.category ?? "meeting");
  const [details, setDetails] = useState(event?.details ?? "");
  const [adjusting, setAdjusting] = useState(false);
  const wheelTime = (parseTime(time) || "09:00").split(":");
  const titleInput = useRef(null);

  useLayoutEffect(() => {
    titleInput.current.focus({ preventScroll: true });

  }, []);

  function submit(e) {
    e.preventDefault();
    if (!title.trim()) return;
    const savedTime = time.trim() ? parseTime(time) : event?.time === "" ? "" : "09:00";
    onSave({ title: title.trim(), details, time: savedTime, category: type });
  }

  return (
    <form className="editor" aria-label={event ? "Edit event" : "Add event"} onSubmit={submit} onKeyDown={(e) => {
      if (e.key === "Escape" && !e.currentTarget.querySelector(":popover-open")) onClose(true);
    }}>
      <header className="note-header"><div><h2>{event ? "Edit event" : "New event"}</h2></div>
        <div className="inline-time" data-adjusting={adjusting}>
          {event?.time === "" && !time && !adjusting ? <span>All day</span> :
            [hours, minutes].map((items, part) => <div className="unit-wheel" key={part}>
              <span className="unit-value">{wheelTime[part]}</span>
              {adjusting && <OptionWheel loop items={items} label={part ? "Minutes" : "Hours"} defaultSelected={Number(wheelTime[part])}
                curve={0} tilt={0} fontSize={.75} spacing={2} inset={0} smoothing={70} soundUrl={clickSound}
                onChange={(_, value) => setTime(previous => {
                  const parts = (previous || "09:00").split(":");
                  parts[part] = value;
                  return parts.join(":");
                })}/>}
              <small>{part ? "Min." : "Hr."}</small>
            </div>)}
          <button type="button" aria-label={adjusting ? "Confirm time" : "Adjust time"} aria-expanded={adjusting}
            onClick={() => setAdjusting(open => !open)}>
            <span key={String(adjusting)}>{adjusting ? <Check size={13}/> : <PencilSimple size={12}/>}</span>
          </button>
        </div>
        <button type="button" className="icon-button editor-icon" aria-label="Cancel" onClick={() => onClose(true)}><X size={16} /></button>
      </header>
      <div className="note-fields">
        <label>Title<input ref={titleInput} placeholder="Event title" maxLength={160} value={title} onChange={e => setTitle(e.target.value)} /></label>
        <label className="note-body">Details<textarea placeholder="Write your notes…" value={details} onChange={e => setDetails(e.target.value)} /></label>

      </div>
      <div className="editor-toolbar">
        <div className="palette" role="group" aria-label="Event category">
          {Object.entries(categories).map(([key, category]) => (
            <button key={key} className="swatch" type="button" style={colorStyle(category)} aria-label={category.label} title={category.label} aria-pressed={type === key} onClick={() => setType(key)}>
              {type === key && <Check size={12} weight="bold" />}
            </button>
          ))}
        </div>
        <span className="category-name" style={colorStyle(categories[type])}>{categories[type].label}</span>
        {event && <button type="button" className="icon-button editor-icon" aria-label="Delete event" title="Delete event" onClick={onDelete}><Trash size={15} /></button>}

        <button className="save-button" type="submit" disabled={!title.trim()}>{event ? "Save" : "Add"}</button>
      </div>
    </form>
  );
}

export function App() {
  const useSystemDate = new URLSearchParams(window.location.search).get("date") === "system";
  const today = useMemo(() => useSystemDate ? new Date() : previewDate, [useSystemDate]);
  const [selected, setSelected] = useState(today);
  const [entries, setEntries] = useState(() => loadEntries(useSystemDate));
  const reduceMotion = useReducedMotion();
  const [reading, setReading] = useState(false);
  const desk = useRef(null);
  const [editor, setEditor] = useState(null);
  const [storageMessage, setStorageMessage] = useState("");
  const tileRef = useRef(null);
  const previousTile = useRef(null);
  useLayoutEffect(() => {
    const tile = tileRef.current;
    const animation = tile.getAnimations()[0];
    const current = getComputedStyle(tile).transform;
    const offset = current === "none" ? new DOMMatrix() : new DOMMatrix(current);
    animation?.cancel();
    const previous = previousTile.current;
    if (previous?.element === tile && !matchMedia("(prefers-reduced-motion: reduce)").matches) {
      const dx = previous.x + offset.m41 - tile.offsetLeft;
      const dy = previous.y + offset.m42 - tile.offsetTop;
      if (dx || dy) tile.animate([
        { transform: `translate(${dx}px,${dy}px)`, easing: "cubic-bezier(.2,.7,.25,1)" },
        { transform: `translate(${-dx*.045}px,${-dy*.045}px)`, offset: .73 },
        { transform: "translate(0,0)" },
      ], { duration: 280 });
    }
    previousTile.current = { element: tile, x: tile.offsetLeft, y: tile.offsetTop };
  }, [selected]);
  const panel = useRef(null);
  const agenda = useRef(null);
  const editorTrigger = useRef(null);
  const selectedKey = dateKey(selected);
  const month = selected.getMonth();
  const year = selected.getFullYear();
  const monthKey = selectedKey.slice(0, 7);
  const todayKey = dateKey(today);
  const byDate = useMemo(() => {
    const index = new Map();
    for (const event of entries) {
      if (!index.has(event.date)) index.set(event.date, []);
      index.get(event.date).push(event);
    }
    return index;
  }, [entries]);
  const monthCount = entries.filter((event) => event.date.startsWith(`${monthKey}-`)).length;
  const eventList = useRef(null);
  useLayoutEffect(() => {
    eventList.current.scrollTop = 0;
  }, [selectedKey]);
  const dayEvents = byDate.get(selectedKey) ?? [];

  useLayoutEffect(() => {
    const outer = panel.current;
    const inner = agenda.current;
    function measure() { outer.style.height = `${inner.offsetHeight}px`; }
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(inner);
    return () => observer.disconnect();
  }, []);

  const slide = {
    initial: { x: reduceMotion ? 0 : "-100%", opacity: 0 },
    animate: { x: 0, opacity: 1 },
    exit: { x: reduceMotion ? 0 : "100%", opacity: 0, pointerEvents: "none" },
    transition: { type: "spring", stiffness: 300, damping: 32, bounce: 0, restDelta: 0.01 },
  };

  function selectDate(date, moveFocus = false) {
    setEditor(null);
    setSelected(date);
    if (moveFocus) requestAnimationFrame(() => document.getElementById(`day-${dateKey(date).slice(0, 7)}-${dateKey(date)}`)?.focus());
  }

  function stepMonth(delta) {
    selectDate(new Date(year, month + delta, 1));
  }

  function handleDateKey(e, date) {
    const offsets = { ArrowLeft: -1, ArrowRight: 1, ArrowUp: -7, ArrowDown: 7 };
    if (!Object.hasOwn(offsets, e.key)) return;
    e.preventDefault();
    selectDate(new Date(date.getFullYear(), date.getMonth(), date.getDate() + offsets[e.key]), true);
  }

  function startEditor(event, trigger) {
    setReading(Boolean(event));
    editorTrigger.current = trigger;
    setEditor(event ?? "new");
  }

  function closeEditor(restoreFocus = false) {
    setEditor(null);
    if (restoreFocus) requestAnimationFrame(() => {
      (editorTrigger.current?.isConnected ? editorTrigger.current : document.getElementById("add-event"))?.focus({ preventScroll: true });
    });
  }

  function updateEntries(next) {
    setEntries(next);
    try {
      localStorage.setItem(storageKey(useSystemDate), JSON.stringify(next));
      setStorageMessage("");
    } catch {
      setStorageMessage("Browser storage is unavailable. Changes last for this session.");
    }
    closeEditor(true);
  }

  function saveEvent(values) {
    const event = { ...values, id: editor === "new" ? crypto.randomUUID() : editor.id, date: selectedKey };
    const next = editor === "new" ? [...entries, event] : entries.map((item) => item.id === event.id ? event : item);
    const sorted = next.sort((a, b) => (a.time || "12:00").localeCompare(b.time || "12:00"));
    updateEntries(sorted);
  }

  return (
    <main className="preview">
      <div ref={desk} className="calendar-desk">
      <section className="calendar" aria-label="Calendar journal">
        <header className="calendar-header">
          <div className="month-title">
            <h1 aria-live="polite"><RotatingText texts={[`${monthName.format(selected)} ${year}`]} transitionKey={monthKey} effect="flip" direction="up" highlight={false} staggerFrom="first" staggerDuration={0.035} auto={false} /></h1>
            <span className="month-count" aria-live="polite"><RollingNumber value={monthCount} duration={480} /><span className="visually-hidden"> {monthCount === 1 ? "event" : "events"}</span></span>
          </div>
          <nav className="month-nav" aria-label="Calendar navigation">
            <button className="today-button" type="button" onClick={() => selectDate(today)}>Today</button>
            <button className="icon-button nav-button" type="button" aria-label="Previous month" onClick={() => stepMonth(-1)}><CaretLeft size={15} weight="bold" /></button>
            <button className="icon-button nav-button" type="button" aria-label="Next month" onClick={() => stepMonth(1)}><CaretRight size={15} weight="bold" /></button>
          </nav>
        </header>
        <div className="month-sheet">
          <div className="calendar-panels">
            <motion.div className="month-layer" initial={false} inert={Boolean(editor)}
              animate={editor ? slide.exit : { ...slide.animate, pointerEvents: "auto", transition: { ...slide.transition, x: { ...slide.transition, from: slide.initial.x }, opacity: { ...slide.transition, from: 0 } } }} transition={slide.transition}>
              <AnimatePresence initial={false}>
                <motion.div className="month-frame" key={monthKey} {...slide}>
          <div className="weekdays" aria-hidden="true">
            {weekdayNames.map((day) => <span key={day}>{day}</span>)}
          </div>
          <div className="dates" aria-label={`Dates for ${monthName.format(selected)} ${year}`}>
            <span aria-hidden="true" className="selection-tile" style={{
              gridColumn: `${selected.getDay() + 1} / span 1`,
              gridRow: `${Math.floor((new Date(year, month, 1).getDay() + selected.getDate() - 1) / 7) + 1} / span 1`,
            }} ref={element => { if (element) tileRef.current = element; }} />
            {monthDays(selected).map((date) => {
              const key = dateKey(date);
              const events = byDate.get(key) ?? [];
              const outside = date.getMonth() !== month;
              const active = key === selectedKey;
              return (
                <button key={key} id={`day-${monthKey}-${key}`} type="button" className="day" data-outside={outside} tabIndex={active ? 0 : -1} aria-current={key === todayKey ? "date" : undefined} aria-pressed={active} aria-label={`${fullDate.format(date)}, ${pluralEvents(events.length)}`} onKeyDown={(e) => handleDateKey(e, date)} onClick={() => selectDate(date)}>
                  <span className="day-number">{date.getDate()}</span>
                  <span className="day-markers" aria-hidden="true">
                    {events.slice(0, events.length > 4 ? 3 : 4).map((event) => <span key={event.id} className="dot" style={colorStyle(categories[event.category] ?? categories.meeting)} />)}
                    {events.length > 4 && <Plus size={5} weight="bold" aria-hidden="true" />}
                  </span>
                </button>
              );
            })}
          </div>
                </motion.div>
              </AnimatePresence>
            </motion.div>
      <AnimatePresence initial={false}>
        {editor && <motion.aside className="note-panel" key="note" aria-label="Event panel"
          {...slide}>
          <AnimatePresence initial={false} mode="sync">
            <motion.div className="note-tab" key={(reading ? "read-" : "edit-") + (editor.id ?? "new")}
              initial={{x:reduceMotion ? 0 : "-100%", opacity:0}} animate={{x:0,opacity:1}}
              exit={{x:reduceMotion ? 0 : "100%",opacity:0,pointerEvents:"none"}}
              transition={{type:"spring",stiffness:300,damping:32,bounce:0,restDelta:.01}}>
          {reading && editor !== "new" ? <article className="note-reader" key={editor.id}>
            <header><h2>{editor.title}</h2><button className="icon-button" aria-label="Close" onClick={() => closeEditor(true)}><X size={16}/></button></header>
            <p>{editor.details}</p><footer><div className="read-meta"><time>{editor.time || "All day"}</time><span className="event-category" style={colorStyle(categories[editor.category] ?? categories.meeting)}>{categories[editor.category]?.label}</span></div><button className="today-button" onClick={() => setReading(false)}>Edit</button></footer>
          </article> : <EventEditor key={editor === "new" ? editor : editor.id} event={editor === "new" ? null : editor} onSave={saveEvent} onClose={closeEditor} onDelete={() => updateEntries(entries.filter((event) => event.id !== editor.id))} /> }
            </motion.div>
          </AnimatePresence>
        </motion.aside>}
      </AnimatePresence>
          </div>
          <div ref={panel} className="agenda-frame">
            <section ref={agenda} className="agenda" aria-label="Daily events">
              <div className="agenda-heading" aria-live="polite">
                <h2>{fullDate.format(selected)}</h2><span aria-hidden="true">·</span><span>{pluralEvents(dayEvents.length)}</span>
              </div>
              <div className="events" ref={eventList}>
                {dayEvents.map((event, slot) => {
                  const category = categories[event.category] ?? categories.meeting;
                  return <button key={slot} type="button" className="event" style={colorStyle(category)} onClick={(e) => startEditor(event, e.currentTarget)}>
                    <span key={selectedKey} className="event-dot" aria-hidden="true" />
                    <span className="event-time"><span className="time-digits">{event.time ? <><RollingNumber mode="roll" pauseOffscreen={false} value={Number(event.time.slice(0, 2))} duration={480} />:<RollingNumber mode="roll" pauseOffscreen={false} value={Number(event.time.slice(3))} format={{ minimumIntegerDigits: 2 }} duration={480} /></> : "All day"}</span></span>
                    <span className="event-title" title={event.title}><span className="title-ink" key={selectedKey + event.id + event.title}><RotatingText texts={[event.title]} effect="flip" direction="up" highlight={false} staggerFrom="first" staggerDuration={0.035} auto={false} animatePresenceInitial /></span></span>
                    <span key={selectedKey + event.category} className="event-category">{category.label}</span>
                  </button>;
                })}
                {dayEvents.length === 0 && <p className="empty">Nothing planned for this day.</p>}
              </div>
                <button id="add-event" className="add-event" type="button" onClick={(e) => startEditor(null, e.currentTarget)}>
                  <span className="add-event-icon" aria-hidden="true"><Plus size={11} weight="bold" /></span> Add event
                </button>
              {storageMessage && <p role="status" className="empty">{storageMessage}</p>}
            </section>
          </div>
        </div>
      </section>

      </div>
    </main>
  );
}
