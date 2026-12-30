import { Button } from "@base-ui/react/button";
import { type ReactNode, useState } from "react";
import { useI18n, useI18nRuntime, useLocaleSnapshot } from "../i18n_hook/index.ts";

export function LocaleSelector(): ReactNode {
	const t = useI18n();
	const runtime = useI18nRuntime();
	const snapshot = useLocaleSnapshot();
	const [dialogOpen, setDialogOpen] = useState(false);

	return (
		<div className="roam-locale-controls" data-testid="locale-controls">
			<label className="roam-locale-label" htmlFor="roam-locale-select">
				<span>{t("pi.shell.locale.label")}</span>
				<select
					id="roam-locale-select"
					className="roam-input roam-locale-select"
					data-testid="locale-selector"
					aria-label={t("pi.shell.locale.label")}
					value={snapshot.locale}
					onChange={(e) => {
						runtime.setLocale(e.target.value);
					}}
				>
					{runtime.supportedLocales.map((item) => (
						<option key={item.tag} value={item.tag}>
							{item.nativeName} ({item.tag})
						</option>
					))}
				</select>
			</label>
			<Button
				className="roam-btn"
				data-testid="open-locale-dialog-btn"
				onClick={() => setDialogOpen(true)}
			>
				{t("pi.shell.locale.dialogTrigger")}
			</Button>
			{dialogOpen ? (
				<div
					className="roam-dialog-backdrop"
					role="dialog"
					aria-modal="true"
					aria-label={t("pi.dialogs.languageTitle")}
					data-testid="locale-dialog"
				>
					<div className="roam-card roam-dialog-card">
						<h2 data-testid="locale-dialog-title">{t("pi.dialogs.languageTitle")}</h2>
						<p data-testid="locale-dialog-desc">{t("pi.dialogs.languageDescription")}</p>
						<p data-testid="locale-dialog-active">
							{t("pi.dialogs.activeLocale", { locale: snapshot.locale })}
						</p>
						<div className="roam-actions">
							{runtime.pinnedLocales.map((item) => (
								<Button
									key={item.tag}
									className={
										snapshot.locale === item.tag
											? "roam-btn roam-btn-primary"
											: "roam-btn"
									}
									data-testid={`dialog-locale-${item.tag}`}
									onClick={() => runtime.setLocale(item.tag)}
								>
									{item.nativeName}
								</Button>
							))}
							<Button
								className="roam-btn"
								data-testid="close-locale-dialog-btn"
								onClick={() => setDialogOpen(false)}
							>
								{t("pi.dialogs.close")}
							</Button>
						</div>
					</div>
				</div>
			) : null}
		</div>
	);
}
