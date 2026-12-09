import { afterEach, describe, expect, it } from "vitest";

import { fixtureAbout } from "./fixtures";
import { createFakeIpc, mountApp, settle } from "./helpers";

afterEach(() => {
  document.body.innerHTML = "";
});

async function openAbout(
  ipc = createFakeIpc(),
): Promise<Awaited<ReturnType<typeof mountApp>>> {
  const mounted = await mountApp(ipc);
  await mounted.wrapper.find('[data-testid="nav-about"]').trigger("click");
  await settle();
  return mounted;
}

describe("about page", () => {
  it("shows version and upstream/engine/patch SHAs from the typed about_info command", async () => {
    const { wrapper } = await openAbout();
    expect(wrapper.find('[data-testid="about-version"]').text()).toContain(fixtureAbout.appVersion);
    expect(wrapper.find('[data-testid="about-upstream-commit"]').text()).toBe(fixtureAbout.upstream.commit);
    expect(wrapper.find('[data-testid="about-engine-commit"]').text()).toBe(
      fixtureAbout.engine.baseCommit,
    );
    expect(wrapper.find('[data-testid="about-patch-sha"]').text()).toBe(fixtureAbout.engine.patchSha256);
    wrapper.unmount();
  });

  it("reports matching pins as verified, not hidden", async () => {
    const { wrapper } = await openAbout();
    expect(wrapper.find('[data-testid="about-patch-match"]').text()).toContain("补丁哈希与 pins 一致");
    expect(wrapper.find('[data-testid="about-base-commit-match"]').text()).toContain(
      "BASE_COMMIT 与 tools.lock.toml 一致",
    );
    wrapper.unmount();
  });

  it("surfaces pin drift instead of presenting a stale SHA as normal", async () => {
    const drifted = {
      ...fixtureAbout,
      engine: {
        ...fixtureAbout.engine,
        patchHashMatchesLock: false,
        baseCommitMatchesLock: false,
      },
    };
    const { wrapper } = await openAbout(createFakeIpc({ about: drifted }));
    expect(wrapper.find('[data-testid="about-patch-match"]').text()).toContain("不一致");
    expect(wrapper.find('[data-testid="about-base-commit-match"]').text()).toContain("不一致");
    wrapper.unmount();
  });

  it("states the independent-fork position and makes no parity claim", async () => {
    const { wrapper } = await openAbout();
    const notice = wrapper.find('[data-testid="about-fork-notice"]').text();
    expect(notice).toContain("独立 fork");
    expect(notice).toContain("不声明与上游完全一致");
    expect(notice).toContain("MIT");
    const all = wrapper.text();
    expect(all).not.toContain("所有上游功能已同步");
    expect(all).not.toContain("full parity");
    expect(all).not.toContain("官方发布");
    wrapper.unmount();
  });

  it("labels demo data and the loopback origin (C08 CORS hand-off)", async () => {
    const { wrapper } = await openAbout();
    expect(wrapper.find('[data-testid="about-mock-badge"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="about-origin"]').text()).toBe("http://127.0.0.1:4317");
    expect(wrapper.text()).toContain("引擎的 CORS 必须固定为此完整来源");
    expect(wrapper.text()).toContain("16 宫格延后：默认构建不暴露");
    wrapper.unmount();
  });

  it("states the privacy posture truthfully for the live account path", async () => {
    // C16f defect 4: the demo-only synthetic-data claim must not ship on the live path.
    const live = createFakeIpc({ about: { ...fixtureAbout, dataSource: "live" } });
    const { wrapper } = await openAbout(live);
    const notice = wrapper.find('[data-testid="about-fork-notice-2"]').text();
    expect(notice).toContain("小米账户");
    expect(notice).not.toContain("合成设备数据");
    wrapper.unmount();
  });

  it("keeps the synthetic-data disclosure for the mock build", async () => {
    const { wrapper } = await openAbout();
    expect(wrapper.find('[data-testid="about-fork-notice-2"]').text()).toContain("合成设备数据");
    wrapper.unmount();
  });

  it("shows feature-matrix counts and the ADR-0004 player policy", async () => {
    const { wrapper } = await openAbout();
    expect(wrapper.find('[data-testid="about-feature-total"]').text()).toContain("45");
    const text = wrapper.text();
    expect(text).toContain("MSE H.264");
    expect(text).toContain("WebRTC PCMA/PCMU");
    expect(text).toContain("docs/adr/0004-player-decision.md");
    expect(text).toContain("C08");
    wrapper.unmount();
  });
});
