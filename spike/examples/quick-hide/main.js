function refresh() {
    return {
        status: {
            state: "idle",
            label: "快捷显隐",
            summary: "授权全局快捷键，按下即可临时把岛收成细线",
        },
    };
}

function event(input) {
    const view = refresh();
    if (input.event.name === "shortcut.triggered") {
        view.islandMinimal = !input.event.islandMinimal;
        view.status.summary = input.event.islandMinimal ? "已恢复常规显示" : "已收成极简细线";
    }
    return view;
}
