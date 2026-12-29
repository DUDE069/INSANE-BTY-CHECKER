(function () {
  window.DesktopExporter = {
    formatDuration(seconds) {
      if (typeof seconds !== "number" || !Number.isFinite(seconds) || seconds <= 0) {
        return "—";
      }
      const hrs = Math.floor(seconds / 3600);
      const mins = Math.floor((seconds % 3600) / 60);
      if (hrs > 0) return `${hrs}h ${mins}m`;
      return `${mins}m`;
    },

    setupModals() {
      const modal = document.getElementById("calibration-modal");
      const openBtn = document.getElementById("btn-calibration");
      if (openBtn && modal) {
        openBtn.addEventListener("click", () => modal.classList.remove("hidden"));
        modal.querySelectorAll("[data-close-modal]").forEach((el) => {
          el.addEventListener("click", () => modal.classList.add("hidden"));
        });
      }
    },
  };
})();
