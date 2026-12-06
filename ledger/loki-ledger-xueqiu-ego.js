// 由 loki-ledger-xueqiu 提供 options，返回已确认订单、现金宝流水和持仓。
const task = await taskSpace("雪球基金账单导入 " + Date.now());
const page = task.page("p1");
let completed = false;
try {
    await page.goto("https://danjuanfunds.com/trade-record");
    await page.waitForFunction(
        () => performance.getEntriesByType("resource").some(entry => entry.name.includes("/djapi/order/p/list")),
        undefined, { timeout: 15000 },
    );
    const result = await page.evaluate(async ({ start, end, recorded, refresh }) => {
        const known = new Set(recorded);
        const incomplete = new Set(refresh);
        const day = value => new Date(Number(value)).toLocaleDateString("sv-SE", { timeZone: "Asia/Shanghai" });
        async function get(path, params) {
            const response = await fetch(path + "?" + new URLSearchParams(params), { credentials: "include" });
            const data = await response.json();
            if (!response.ok || data.result_code !== 0 || !data.data) {
                throw new Error(path + " 请求失败 " + response.status + "/" + data.result_code);
            }
            return data.data;
        }
        async function list(path, cursor) {
            const seen = new Set();
            const result = [];
            let id;
            let previous = null;
            let ordered = true;
            for (let page = 1; page <= 1000; page++) {
                const data = await get(path, { page, size: 100, type: "all", ...(id ? { id } : {}) });
                if (!Array.isArray(data.items)) throw new Error(path + " 缺少交易列表");
                if (!data.items.length) return result;
                let added = 0;
                for (const row of data.items) {
                    const key = String(cursor ? row.id : row.order_id);
                    if (!/^\d+$/.test(key) || !Number.isFinite(Number(row.created_at))) {
                        throw new Error(path + " 交易编号或时间无效");
                    }
                    const timestamp = Number(row.created_at);
                    if (previous !== null && timestamp > previous) ordered = false;
                    previous = timestamp;
                    if (seen.has(key)) continue;
                    seen.add(key);
                    added++;
                    const date = day(timestamp);
                    if (date >= start && date < end) result.push({ ...row, date });
                }
                if (!added) throw new Error(path + " 分页没有前进");
                if (cursor) {
                    id = String(data.items.at(-1).id);
                    if (ordered && day(data.items.at(-1).created_at) < start) return result;
                }
            }
            throw new Error(path + " 未找到分页终点");
        }
        const orders = await list("/djapi/order/p/list", false);
        const candidates = orders.filter(row =>
            !known.has(String(row.order_id)) || incomplete.has(String(row.order_id)));
        const wanted = candidates.filter(row =>
            ["success", "sub_success"].includes(row.status));
        const pending = candidates.filter(row =>
            !["success", "sub_success", "failed", "fail", "undo"].includes(row.status));
        const cash = (wanted.some(row => !known.has(String(row.order_id)))
            ? await list("/djapi/moneyfund/orders", true) : [])
            .filter(row => row.status_desc === "交易成功")
            .map(row => ({
                id: String(row.id), date: row.date, action: row.action_desc,
                amount: String(row.amount), last4: String(row.bankcard_no ?? "").slice(-4),
            }));
        const fields = block => Object.fromEntries((block?.items ?? []).map(item => [item.left?.text, item.right?.text]));
        const output = [];
        for (const order of wanted) {
            const orderId = String(order.order_id);
            if (order.busin_flag !== "B22" || !["定投", "买入"].includes(order.action_desc)) {
                throw new Error(order.date + " " + order.action_desc + " " + orderId + " 缺少已适配的确认明细");
            }
            const detail = await get("/djapi/fundx/ti/trade/detail", { order_id: orderId });
            const ids = [...new Set((detail.common_order_detail_blocks ?? [])
                .flatMap(block => block.module_list ?? []).flatMap(module => module.items ?? [])
                .map(item => item.url && new URL(item.url, location.href).searchParams.get("order_id"))
                .filter(Boolean))];
            if (!ids.length) throw new Error(orderId + " 缺少子基金订单");
            const trades = await Promise.all(ids.map(async id => {
                const row = await get("/djapi/fundx/trade_fe/fund/order", { parent_order_id: id });
                const blocks = row.infos_block?.blocks ?? [];
                const apply = fields(blocks.find(b => b.title?.text === "买入申请信息"));
                const confirm = fields(blocks.find(b => b.title?.text === "买入确认信息"));
                return {
                    id, code: row.order_info?.fd_code, name: apply["产品名称"] || row.order_info?.fd_name,
                    payment: apply["支付方式"], amount: confirm["确认金额"], shares: confirm["确认份额"],
                    date: confirm["净值日期"] || confirm["确认日期"], fee: confirm["手续费"],
                };
            }));
            if (trades.some(trade => !trade.amount || !trade.shares || !trade.date)) {
                pending.push(order);
                continue;
            }
            output.push({
                id: orderId, date: order.date, action: order.action_desc,
                plan: detail.head_block?.[0]?.text || order.name, amount: String(order.amount), trades,
            });
        }
        const holdings = [];
        if (output.length) {
            const names = [...new Set(output.map(order => order.plan.replace(/^(?:子)?账户｜/, "")))];
            const assets = await get("/djapi/fundx/profit/assets/gain", { gains: '["private"]' });
            const accounts = assets.items.flatMap(item => item.invest_account_list ?? []);
            for (const name of names) {
                const matches = accounts.filter(account => account.invest_account_name === name);
                if (matches.length !== 1) throw new Error("无法唯一找到雪球基金账户 " + name);
                const summary = await get("/djapi/fundx/profit/assets/summary", {
                    invest_account_id: matches[0].invest_account_id,
                });
                if (!Array.isArray(summary.items) || !summary.items.length ||
                    summary.items.some(item => item.volume == null || item.market_value == null)) {
                    throw new Error("雪球基金持仓明细缺失 " + name);
                }
                holdings.push({
                    plan: name, date: day(Date.now()), market_value: String(summary.total_assets),
                    funds: summary.items.map(item => ({
                        code: item.fd_code, name: item.fd_name, shares: String(item.volume),
                        market_value: String(item.market_value), nav_date: item.nav_date,
                    })),
                });
            }
        }
        return { orders: output, cash, pending_dates: pending.map(row => row.date), holdings };
    }, options);
    console.log("XUEQIU_JSON " + JSON.stringify(result));
    completed = true;
} catch (error) {
    console.log("XUEQIU_ERROR " + error.message);
    await task.handOff();
} finally {
    if (completed) await task.finish({ keep: [] });
}
