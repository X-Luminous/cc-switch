import { QueryClientProvider } from "@tanstack/react-query";
import {
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { describe, expect, it, onTestFinished, vi } from "vitest";
import { ProviderCard } from "@/components/providers/ProviderCard";
import { ProviderCardActions } from "@/components/providers/ProviderCardActions";
import type { CardPresentation } from "@/components/providers/presentation";
import { server } from "../msw/server";
import { createTestQueryClient } from "../utils/testQueryClient";

async function openMenu(presentation: CardPresentation) {
  const user = userEvent.setup();
  render(
    <ProviderCardActions
      providerName="Kimi"
      presentation={presentation}
      onEdit={vi.fn()}
      onDelete={vi.fn()}
      onDuplicate={vi.fn()}
    />,
  );
  await user.click(
    screen.getByRole("button", { name: "providerCard.action.more" }),
  );
  return { user, menu: await screen.findByRole("menu") };
}

describe("ProviderCardActions — mode items in the more menu", () => {
  it("lists them first", async () => {
    const onSelect = vi.fn();
    const { user, menu } = await openMenu({
      buttons: [],
      chips: [],
      menuItems: [
        {
          key: "setDefault",
          label: "providerCard.action.setDefault",
          onSelect,
        },
      ],
    });

    const items = within(menu).getAllByRole("menuitem");
    expect(items[0]).toHaveTextContent("providerCard.action.setDefault");
    expect(items[1]).toHaveTextContent("provider.duplicate");

    await user.click(items[0]);
    expect(onSelect).toHaveBeenCalledTimes(1);
  });

  it("keeps a disabled one listed with its reason", async () => {
    const onSelect = vi.fn();
    const { user, menu } = await openMenu({
      buttons: [],
      chips: [],
      menuItems: [
        {
          key: "setDefault",
          label: "providerCard.action.setDefault",
          disabledReason: "providerCard.reason.defaultWhileRouting",
          onSelect,
        },
      ],
    });

    const item = within(menu).getAllByRole("menuitem")[0];
    expect(item).toHaveAttribute("aria-disabled", "true");
    expect(item).toHaveTextContent("providerCard.reason.defaultWhileRouting");
    await user.click(item);
    expect(onSelect).not.toHaveBeenCalled();
  });

  it("opens a submenu to pick the default model", async () => {
    const onSelect = vi.fn();
    const pick = vi.fn();
    const { user, menu } = await openMenu({
      buttons: [],
      chips: [],
      menuItems: [
        {
          key: "setDefault",
          label: "providerCard.action.setDefault",
          onSelect,
          submenu: {
            title: "openclaw.selectDefaultModel",
            options: [
              {
                key: "m-1",
                label: "Model 1",
                detail: "m-1",
                onSelect: vi.fn(),
              },
              { key: "m-2", label: "m-2", onSelect: pick },
            ],
          },
        },
      ],
    });

    const trigger = within(menu).getAllByRole("menuitem")[0];
    expect(trigger).toHaveTextContent("providerCard.action.setDefault");
    await user.click(trigger);
    const submenu = (await screen.findAllByRole("menu")).at(-1)!;
    expect(submenu).toHaveTextContent("openclaw.selectDefaultModel");
    // jsdom 里点子菜单项不会触发选择，改用键盘选
    fireEvent.keyDown(within(submenu).getByRole("menuitem", { name: "m-2" }), {
      key: "Enter",
    });
    expect(pick).toHaveBeenCalledTimes(1);
    expect(onSelect).not.toHaveBeenCalled();
  });

  it("shows only the usual items when the mode has none", async () => {
    const { menu } = await openMenu({ buttons: [], chips: [] });

    expect(
      within(menu)
        .getAllByRole("menuitem")
        .map((item) => item.textContent),
    ).toEqual(["provider.duplicate", "common.delete"]);
  });
});

it("launches the current direct Codex card through its own menu command", async () => {
  const agent = vi
    .spyOn(navigator, "userAgent", "get")
    .mockReturnValue("Windows NT 10.0");
  onTestFinished(() => agent.mockRestore());
  const requests: unknown[] = [];
  server.use(
    http.post("http://tauri.local/open_codex_desktop", async ({ request }) => {
      requests.push(await request.json());
      return new HttpResponse(null, { status: 204 });
    }),
  );
  const user = userEvent.setup();
  const switchProvider = vi.fn();
  const client = createTestQueryClient();
  const card = {
    provider: {
      id: "desktop-card",
      name: "Desktop fixture",
      settingsConfig: { config: "", auth: { OPENAI_API_KEY: "fixture" } },
      meta: { codexDesktopProxyUrl: "http://127.0.0.1:35472" },
    },
    appId: "codex" as const,
    onDelete: vi.fn(),
    onEdit: vi.fn(),
    onOpenWebsite: vi.fn(),
  };
  const { rerender } = render(
    <ProviderCard
      {...card}
      isCurrent={false}
      presentation={{
        buttons: [
          {
            key: "switch",
            label: "providerCard.action.switch",
            onClick: switchProvider,
          },
        ],
        chips: [],
      }}
    />,
    {
      wrapper: ({ children }) => (
        <QueryClientProvider client={client}>{children}</QueryClientProvider>
      ),
    },
  );
  await user.click(
    screen.getByRole("button", { name: "providerCard.action.switch" }),
  );
  expect(switchProvider).toHaveBeenCalledTimes(1);
  expect(requests).toEqual([]);

  rerender(
    <ProviderCard
      {...card}
      isCurrent
      presentation={{ tone: "direct", buttons: [], chips: [] }}
    />,
  );
  await user.click(
    screen.getByRole("button", { name: "providerCard.action.more" }),
  );
  await user.click(
    within(await screen.findByRole("menu")).getByRole("menuitem", {
      name: "codexDesktop.launch",
    }),
  );
  await waitFor(() =>
    expect(requests).toEqual([{ providerId: card.provider.id }]),
  );
  expect(switchProvider).toHaveBeenCalledTimes(1);
});

describe("ProviderCardActions — open terminal", () => {
  it("is a button on the card, not an item in the more menu", async () => {
    const user = userEvent.setup();
    const onOpenTerminal = vi.fn();
    render(
      <ProviderCardActions
        providerName="Claude Official"
        presentation={{ buttons: [], chips: [] }}
        onEdit={vi.fn()}
        onDelete={vi.fn()}
        onDuplicate={vi.fn()}
        onOpenTerminal={onOpenTerminal}
      />,
    );

    await user.click(
      screen.getByRole("button", { name: "providerCard.action.openTerminal" }),
    );
    expect(onOpenTerminal).toHaveBeenCalledTimes(1);

    await user.click(
      screen.getByRole("button", { name: "providerCard.action.more" }),
    );
    const menu = await screen.findByRole("menu");
    expect(
      within(menu).queryByRole("menuitem", { name: "provider.openTerminal" }),
    ).not.toBeInTheDocument();
  });

  // 只能经路由用的卡：按钮留着（卡片对齐），置灰、点了不开终端，原因挂在按钮上
  it("stays on the card but is disabled with its reason", async () => {
    const user = userEvent.setup();
    const onOpenTerminal = vi.fn();
    render(
      <ProviderCardActions
        providerName="GitHub Copilot"
        presentation={{ buttons: [], chips: [] }}
        onEdit={vi.fn()}
        onDelete={vi.fn()}
        onOpenTerminal={onOpenTerminal}
        openTerminalDisabledReason="provider.openTerminalNeedsRoute"
      />,
    );

    const button = screen.getByRole("button", {
      name: "providerCard.action.openTerminal",
    });
    expect(button).toHaveAttribute("aria-disabled", "true");
    await user.click(button);
    expect(onOpenTerminal).not.toHaveBeenCalled();
    expect(await screen.findByRole("tooltip")).toHaveTextContent(
      "provider.openTerminalNeedsRoute",
    );
  });

  it("isn't shown for apps without it", () => {
    render(
      <ProviderCardActions
        providerName="Kimi"
        presentation={{ buttons: [], chips: [] }}
        onEdit={vi.fn()}
        onDelete={vi.fn()}
      />,
    );
    expect(
      screen.queryByRole("button", {
        name: "providerCard.action.openTerminal",
      }),
    ).not.toBeInTheDocument();
  });
});
