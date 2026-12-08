"use strict";
const byId = id => document.getElementById(id);
const root = new URL("../../v1/", location.href);
const proposalId = location.pathname.split("/").pop();
let token;
let proposal;
async function api(path, command, access) {
    const headers = {};
    if (access) headers.Authorization = "Bearer " + access;
    if (command) headers["Content-Type"] = "application/json";
    const response = await fetch(new URL(path, root), {
        method: command ? "POST" : "GET", headers,
        body: command ? JSON.stringify(command) : undefined,
        credentials: "omit", redirect: "error", cache: "no-store",
    });
    if (!response.ok) throw new Error(String(response.status));
    return response.json();
}
byId("load").onclick = async () => {
    const button = byId("load");
    button.disabled = true;
    try {
        const session = await api("auth/sessions", {email: byId("email").value, password: byId("password").value});
        byId("password").value = "";
        token = session.access_token;
        proposal = await api("community/proposals/" + encodeURIComponent(proposalId), null, token);
        const memberships = await api("account/memberships", null, token);
        for (const member of memberships.filter(m => ["owner", "admin"].includes(m.role))) {
            byId("workspace").add(new Option(member.name, member.tenant_id));
        }
        byId("title").textContent = proposal.snapshot.title;
        byId("preview").textContent = JSON.stringify({target: proposal.target, snapshot: proposal.snapshot,
            omitted_items: proposal.omitted_items, client: proposal.client_label}, null, 2);
        byId("login").hidden = true;
        byId("review").hidden = false;
        byId("status").textContent = "";
    } catch (e) {
        byId("status").textContent = "无法查看提案 (" + e.message + ")";
    } finally { button.disabled = false; }
};
byId("approve").onclick = async () => {
    const button = byId("approve");
    button.disabled = true;
    try {
        const workspace = await api("auth/sessions/workspace", {tenant_id: byId("workspace").value}, token);
        const result = await api("community/approvals", {proposal_id: proposalId,
            snapshot_digest: proposal.receipt.snapshot_digest, license: "CC-BY-SA-4.0"}, workspace.access_token);
        byId("review").hidden = true;
        byId("status").textContent = "已发布 v" + result.public_version;
        token = undefined;
    } catch (e) {
        byId("status").textContent = "发布失败 (" + e.message + ")";
        button.disabled = false;
    }
};
