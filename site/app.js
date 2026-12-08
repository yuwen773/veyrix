(() => {
  const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  const reveals = document.querySelectorAll(".reveal");

  if (reducedMotion || !("IntersectionObserver" in window)) {
    reveals.forEach((el) => el.classList.add("is-visible"));
  } else {
    const observer = new IntersectionObserver(
      (entries) => {
        entries.forEach((entry) => {
          if (entry.isIntersecting) {
            entry.target.classList.add("is-visible");
            observer.unobserve(entry.target);
          }
        });
      },
      { threshold: 0.14, rootMargin: "0px 0px -24px 0px" }
    );
    reveals.forEach((el) => observer.observe(el));
  }

  const menuToggle = document.getElementById("menu-toggle");
  const mobileDrawer = document.getElementById("mobile-drawer");
  if (menuToggle && mobileDrawer) {
    menuToggle.addEventListener("click", () => {
      const open = mobileDrawer.classList.toggle("is-open");
      menuToggle.setAttribute("aria-expanded", String(open));
    });
    mobileDrawer.querySelectorAll("a").forEach((link) => {
      link.addEventListener("click", () => {
        mobileDrawer.classList.remove("is-open");
        menuToggle.setAttribute("aria-expanded", "false");
      });
    });
  }

  const snippets = {
    cli: {
      label: "PowerShell (管理员终端)",
      code: `& ".\\veyrix.exe" setup
& ".\\veyrix.exe" install
& "C:\\Program Files\\Veyrix\\veyrix.exe" config set --allow-active-disconnect true
& "C:\\Program Files\\Veyrix\\veyrix.exe" status`,
    },
    verify: {
      label: "PowerShell (核验下载哈希)",
      code: `Get-Content SHA256SUMS.txt
Get-FileHash -Algorithm SHA256 ".\\Veyrix_0.4.0-rc.1_x64-setup.exe" | Format-List`,
    },
  };

  let activeKey = "cli";
  const tabButtons = document.querySelectorAll(".tab-btn");
  const codeLabel = document.getElementById("code-label");
  const codeContent = document.getElementById("code-content");
  const copyBtn = document.getElementById("copy-btn");
  const copyStatus = document.getElementById("copy-status");

  function renderSnippet(key) {
    const item = snippets[key];
    if (!item || !codeLabel || !codeContent) return;
    activeKey = key;
    codeLabel.textContent = item.label;
    codeContent.textContent = item.code;
    if (copyStatus) copyStatus.textContent = "";
    tabButtons.forEach((btn) => {
      btn.setAttribute("aria-selected", String(btn.dataset.tab === key));
    });
  }

  tabButtons.forEach((btn) => {
    btn.addEventListener("click", () => {
      if (btn.dataset.tab) renderSnippet(btn.dataset.tab);
    });
  });

  if (copyBtn) {
    copyBtn.addEventListener("click", async () => {
      const text = snippets[activeKey]?.code ?? "";
      if (!text) return;
      try {
        await navigator.clipboard.writeText(text);
        if (copyStatus) copyStatus.textContent = "已复制命令到剪贴板。";
      } catch {
        if (copyStatus) copyStatus.textContent = "当前浏览器未授予剪贴板权限，请手动选中复制。";
      }
    });
  }

  renderSnippet("cli");
})();
