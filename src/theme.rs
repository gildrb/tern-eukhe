pub const STYLESHEET: &str = r##"


.sf-col[data-role='omp.welcome'] {
	display: flex;
	flex-direction: column;
	align-items: center;
	justify-content: center;
	box-sizing: border-box;
	width: 100%;
	max-width: var(--rd-measure, 820px);

	height: calc(100vh - 255px);
	min-height: 120px;
	margin: 0 auto;
	padding: 0 24px !important;
	gap: 0 !important;
}
.sf-text[data-role='omp.welcome.quote'] {
	max-width: 14em;
	margin: 0 auto !important;
	font: 500 26px/1.2 var(--sans) !important;
	text-align: center;
	letter-spacing: -0.004em;
}
.sf-card[data-role='omp.user'] .sf-md .md,
.sf-col[data-role='omp.assistant'] > .sf-md .md {
	font: inherit !important;
	letter-spacing: inherit;
	color: var(--t1);
}
.sf-card[data-role='omp.user'] .sf-md .md p,
.sf-col[data-role='omp.assistant'] > .sf-md .md p {
	margin: 0 0 10px !important;
}
.sf-card[data-role='omp.user'] .sf-md .md > :last-child,
.sf-col[data-role='omp.assistant'] > .sf-md .md > :last-child {
	margin-bottom: 0 !important;
}
.sf-card[data-role='omp.user'] .sf-md .md :not(pre) > code,
.sf-col[data-role='omp.assistant'] > .sf-md .md :not(pre) > code {
	font: 12.5px/1.6 var(--tv-font, var(--mono)) !important;
	letter-spacing: 0;
}
.sf-md .md .code-head {
	height: 32px;
	padding: 0 8px 0 12px !important;
	font: 12px/1.3 var(--sans) !important;
	letter-spacing: -0.003em;
	color: var(--t3) !important;
}
.sf-section[data-role^='omp.thinking'].collapsible > .sf-section-head:hover {
	color: var(--t1) !important;
}
.sf-section[data-role^='omp.thinking'] > .sf-section-body {
	font: 12.5px/1.4 var(--sans);
	color: var(--t3);
}
.sf-card[data-role='omp.error'] > .sf-card-body {
	padding: 0 12px 10px;
	font: 12.5px/1.45 var(--sans);
	color: var(--t3);
}
.sf-rule.v-note .sf-rule-ic {
	color: var(--t3);
}


.sf-tool[data-role^='omp.tool.'] {
	border-radius: 10px !important;
}
.sf-tool.card[data-role^='omp.tool.'] {
	border-radius: 10px !important;
	background: var(--bg-4) !important;
	box-shadow: inset 0 0 0 1px var(--l1) !important;
}
.sf-tool.card[data-role^='omp.tool.'].st-running,
.sf-tool.card[data-role^='omp.tool.'].st-pending {
	background: var(--live-tint) !important;
	box-shadow: inset 0 0 0 1px var(--live-border) !important;
}
.sf-tool.card[data-role^='omp.tool.'].st-error {
	background: var(--bad-tint) !important;
	box-shadow: inset 0 0 0 1px var(--bad-border) !important;
}
.sf-tool[data-role^='omp.tool.'] > .sf-tool-head {
	min-height: 26px !important;
	gap: 8px !important;
	margin: 0 !important;
	padding: 0 6px !important;
	border-radius: 8px !important;
}
.sf-tool.card[data-role^='omp.tool.'] > .sf-tool-head {
	min-height: 36px !important;
	padding: 0 10px !important;
	border-radius: 10px !important;
}
.sf-tool.collapsible[data-role^='omp.tool.'] > .sf-tool-head:hover {
	background: var(--fill-2) !important;
}
.sf-tool-ic {
	width: 14px;
	height: 14px;
	color: var(--t3) !important;
}
.sf-tool-ic .ico {
	width: 14px;
	height: 14px;
}
.sf-tool-line {
	gap: 8px;
}
.sf-tool-title {
	font: 500 12.5px/1.3 var(--sans);
	letter-spacing: -0.003em;
}
.sf-tool-meta,
.sf-tool-time {
	font: 11.5px/1 var(--sans);
	color: var(--t3);
}
.sf-tool.card[data-role^='omp.tool.'] > .sf-tool-body {
	margin: 0 !important;
	padding: 2px 10px 10px !important;
	gap: 8px !important;
	box-shadow: none !important;
}
.sf-tool[data-role^='omp.tool.'] > .sf-tool-more {
	margin: 4px 0 0 0 !important;
	font: 12px/1.4 var(--sans) !important;
	color: var(--t3) !important;
}
[data-role='omp.tool.files'] {
	display: flex !important;
	flex-direction: column !important;
	flex-wrap: nowrap !important;
	gap: 0 !important;
}
.sf-tool-body .sf-row[data-role='omp.tool.file'] {
	flex: 1 1 100%;
	min-height: 24px;
	height: auto !important;
	padding: 2px 6px !important;
	border-radius: 8px !important;
	background: transparent !important;
	box-shadow: none !important;
	font: 12.5px/1.3 var(--sans);
	color: var(--t3);
}
[data-role='omp.working.label'] {
	font: 500 12.5px/1.4 var(--sans) !important;
	color: var(--t3) !important;
	overflow: hidden;
}
[data-role='omp.composer.chips'] {
	max-height: 160px;
	overflow-y: auto;
}
[data-role='eukhe.attachment'] {
	max-width: 100%;
}
.sf-row[data-role='eukhe.attachment'] {
	flex: 0 1 auto;
	width: auto;
	background: var(--fill-1);
	border-radius: 10px;
	padding: 4px !important;
}
[data-role='eukhe.attachment'] .sf-image {
	object-fit: contain;
}
[data-role='eukhe.attachment'] :is(.att-act, .sf-button) {
	min-width: 32px;
	min-height: 32px;
}
[data-role='eukhe.attachment'] .sf-text {
	min-width: 0;
	max-width: 24ch;
	overflow: hidden;
	text-overflow: ellipsis;
	white-space: nowrap;
}
.sf-meter[data-role='omp.composer.context'] {
	position: static !important;
	left: auto !important;
	right: auto !important;
	top: auto !important;
	z-index: auto !important;
	display: flex !important;
	align-items: center !important;
	flex: 0 1 auto !important;
	gap: 6px !important;
	width: auto !important;
	min-width: 0 !important;
	height: 20px !important;
	margin-left: 2px;
	--sf-mt-gap: 0px;
}
[data-role='omp.composer.context'] .sf-mt-track {
	position: relative !important;
	flex: 0 1 48px !important;
	left: auto !important;
	right: auto !important;
	top: auto !important;
	width: 48px !important;
	min-width: 24px !important;
	height: 3px !important;
	border-radius: 999px !important;
	background: var(--fill-2) !important;
	overflow: hidden;
}
[data-role='omp.composer.context'] .sf-mt-rail {
	border-radius: 999px !important;
	background: var(--fill-2) !important;
}
[data-role='omp.composer.context'] :is(.sf-mt-fill, .sf-mt-part) {
	height: 100% !important;
	border-radius: 999px !important;
	background-color: var(--accent) !important;
}
[data-role='omp.composer.context'][data-level='warn'] :is(.sf-mt-fill, .sf-mt-part) {
	background-color: var(--warn) !important;
}
[data-role='omp.composer.context'][data-level='bad'] :is(.sf-mt-fill, .sf-mt-part) {
	background-color: var(--bad) !important;
}
[data-role='omp.composer.context'] :is(.sf-mt-lbl, .sf-mt-total) {
	position: static !important;
	left: auto !important;
	right: auto !important;
	top: auto !important;
	width: auto !important;
	margin: 0 !important;
	text-align: left !important;
	font: 11px/1.3 var(--sans);
	color: var(--t2);
}
[data-role='omp.composer.line'] {
	flex: none;
	align-items: flex-start;
	gap: 8px;
	flex-wrap: wrap;
	row-gap: 6px;
	min-height: 22px;
}
[data-role='omp.composer.line'] > .sf-editor {
	flex: 1 1 0;
	min-width: 60%;
	min-height: 22px;
	padding: 0 !important;
	border-radius: 0 !important;
	background: none !important;
	box-shadow: none !important;
	font: 14px/22px var(--sans) !important;
	letter-spacing: 0;
}
[data-role='omp.composer.line'] > .sf-editor.focused {
	background: none !important;
	box-shadow: none !important;
}
.sf-col[data-role^='omp.editor'] .sf-ed-ph {
	color: var(--t3) !important;
}
.sf-row[data-role='omp.composer.bar'] {
	align-items: center;
	min-height: 30px !important;
	gap: 6px !important;
	margin: 2px 0 0 !important;
	padding: 0 !important;
}
.sf-row[data-role='omp.composer.model'],
.sf-row[data-role='omp.composer.project'] {
	display: inline-flex;
	align-items: center;
	flex: 0 1 auto;
	height: 28px !important;
	gap: 5px !important;
	padding: 0 8px !important;
	border-radius: 8px !important;
	background: transparent !important;
	box-shadow: none !important;
	font: 500 12.5px/1 var(--sans) !important;
	color: var(--t3) !important;
}
.sf-status[data-role='omp.composer.extras'] .sf-seg {
	height: 24px;
	padding: 0 4px;
	border-radius: 8px;
	background: transparent !important;
	box-shadow: none !important;
	color: var(--t3) !important;
}
.sf-status[data-role='omp.composer.extras'] .sf-seg-t {
	font: 12px/1 var(--sans) !important;
	font-variant-numeric: tabular-nums;
	color: var(--t3) !important;
}
.sf-button:is([data-role='omp.composer.send'], [data-role='omp.composer.stop']) {
	min-width: 28px;
	min-height: 28px;
	padding: 0;
	border-radius: 50%;
}
.sf-ov-body {
	display: flex;
	flex-direction: column;
	gap: 12px;
	padding: 16px 18px;
}
.sf-ov-foot {
	padding: 10px 14px;
	box-shadow: inset 0 1px 0 var(--l1);
}
.sf-overlay .sf-list .sf-item {
	min-height: 32px;
	padding: 0 10px;
	border-radius: 10px;
	font: 13px/1.4 var(--sans);
	color: var(--t3);
}
.sf-overlay[data-role='omp.autocomplete'] .sf-ov-card {
	border-radius: 12px !important;
}
.sf-overlay[data-role='omp.autocomplete'] .sf-ov-body {
	gap: 2px;
	padding: 4px;
}
.sf-overlay[data-role='omp.autocomplete'] .sf-list .sf-item {
	min-height: 30px;
	border-radius: 8px;
}

@media (max-width: 720px) {
	.sf-col[data-role^='omp.editor'] {
		width: calc(100% - 24px) !important;
	}
	.sf-card[data-role='omp.user'] > .sf-card-body {
		max-width: 88% !important;
	}
	[data-role='eukhe.attachment'] :is(.att-act, .sf-button),
	[data-role='omp.composer.send'],
	[data-role='omp.composer.stop'] {
		min-width: 44px !important;
		min-height: 44px !important;
	}
	[data-role='omp.composer.bar'] {
		height: auto !important;
		min-height: 44px !important;
	}
	.sf-overlay[data-role='omp.autocomplete'] .sf-list .sf-item,
	[data-role='omp.btn'] {
		min-height: 44px;
	}
}
"##;
