export const previewDate = new Date(2026, 4, 4);
export const storageKey = system => system ? "daozai.calendar-journal.local.v1" : "daozai.calendar-journal.reference.v1";

export const categories = {
  meeting: { label: "Meeting", color: "#4968d1", background: "#edf1fe" },
  ship: { label: "Ship", color: "#168568", background: "#e5f5ee" },
  review: { label: "Review", color: "#ae6519", background: "#f9edda" },
  focus: { label: "Focus", color: "#7f50c3", background: "#f1e9fb" },
  personal: { label: "Personal", color: "#ba417d", background: "#fae9f1" },
};

export const dateKey = (date) => [
  date.getFullYear(),
  String(date.getMonth() + 1).padStart(2, "0"),
  String(date.getDate()).padStart(2, "0"),
].join("-");

export function monthDays(month) {
  const year = month.getFullYear();
  const index = month.getMonth();
  const start = new Date(year, index, 1).getDay();
  return Array.from({ length: 42 }, (_, day) => new Date(year, index, day - start + 1));
}

export function parseTime(value) {
  const match = value.trim().match(/^(\d{1,2})(?::(\d{2}))?$/);
  if (!match || Number(match[1]) > 23 || Number(match[2] ?? 0) > 59) return null;
  return `${match[1].padStart(2, "0")}:${match[2] ?? "00"}`;
}

const referenceDays = {
  3: [["10:00", "Long run", "personal"]],
  4: [["09:30", "Standup", "meeting"], ["14:00", "Design review with Alex", "review"], ["18:00", "Yoga class", "personal"]],
  5: [["10:00", "1:1 with manager", "meeting"], ["15:00", "Code review session", "review"]],
  9: [["10:00", "Coffee with mentor", "personal"]],
  14: [["11:00", "Customer call", "meeting"], ["", "Write spec", "focus"], ["19:30", "Date night", "personal"]],
  26: [["09:30", "All-hands", "meeting"], ["13:00", "Ship analytics tab", "ship"], ["18:00", "Yoga class", "personal"]],
};

const monthPattern = [
  "mfp", "p", "p", "mrp", "mr", "fp", "msp", "mr", "p", "p", "mfp", "mrp", "rs", "mfp", "mrs", "p",
  "p", "mr", "mf", "rsp", "msp", "f", "p", "p", "mr", "msp", "rp", "msp", "ms", "p", "p",
];

const sampleEvents = {
  m: ["09:30", "Project sync", "meeting"],
  s: ["12:00", "Publish updates", "ship"],
  r: ["14:00", "Review drafts", "review"],
  f: ["16:00", "Focus time", "focus"],
  p: ["18:00", "Evening plans", "personal"],
};

const previewTitles = {
  "Long run": "长距离慢跑",
  "Standup": "晨间站会",
  "Design review with Alex": "和 Alex 评审设计稿",
  "Yoga class": "瑜伽课",
  "1:1 with manager": "和主管一对一沟通",
  "Code review session": "代码评审",
  "Coffee with mentor": "和导师喝咖啡",
  "Customer call": "客户电话",
  "Write spec": "写需求说明",
  "Date night": "晚间约会",
  "All-hands": "全员会议",
  "Ship analytics tab": "上线数据分析页",
  "Project sync": "同步项目进度",
  "Publish updates": "发布更新",
  "Review drafts": "审阅初稿",
  "Focus time": "专注时间",
  "Evening plans": "晚间安排",
  "Dinner": "晚餐"
};

export function loadEntries(useSystemDate) {
  try {
    const raw = localStorage.getItem(storageKey(useSystemDate));
    if (raw !== null) {
      const entries = JSON.parse(raw);
      if (Array.isArray(entries)) return useSystemDate ? entries : entries.map(entry => Object.hasOwn(previewTitles, entry.title) ? { ...entry, title: previewTitles[entry.title] } : entry);
    }
  } catch {
    // The demo also runs in browsers with local storage disabled.
  }
  if (useSystemDate) return [];
  return monthPattern.flatMap((pattern, index) => {
    const day = index + 1;
    const samples = referenceDays[day] ?? [...pattern].map((type) => sampleEvents[type]);
    return samples.map(([time, title, category], i) => ({
      id: `sample-${day}-${i}`,
      date: dateKey(new Date(2026, 4, day)),
      time,
      title: previewTitles[title] ?? title,
      category,
    }));
  });
}
