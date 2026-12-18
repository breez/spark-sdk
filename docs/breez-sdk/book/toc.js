// Populate the sidebar
//
// This is a script, and not included directly in the page, to control the total size of the book.
// The TOC contains an entry for each page, so if each page includes a copy of the TOC,
// the total size of the page becomes O(n**2).
class MDBookSidebarScrollbox extends HTMLElement {
    constructor() {
        super();
    }
    connectedCallback() {
        this.innerHTML = '<ol class="chapter"><li class="chapter-item affix "><li class="part-title">API Overview</li><li class="chapter-item "><a href="guide/about_breez_sdk_spark.html">About Breez SDK</a></li><li class="chapter-item "><a href="guide/getting_started.html">Getting started</a><a class="toggle"><div>❱</div></a></li><li><ol class="section"><li class="chapter-item "><a href="guide/install.html">Installing the SDK</a><a class="toggle"><div>❱</div></a></li><li><ol class="section"><li class="chapter-item "><a href="guide/install_ios_swift.html">iOS/Swift</a></li><li class="chapter-item "><a href="guide/install_android_kotlin.html">Android/Kotlin</a></li><li class="chapter-item "><a href="guide/install_kotlin_multiplatform.html">Kotlin Multiplatform</a></li><li class="chapter-item "><a href="guide/install_javascript.html">Javascript/Typescript (Wasm)</a></li><li class="chapter-item "><a href="guide/install_react_native.html">React Native/Expo</a></li><li class="chapter-item "><a href="guide/install_rust.html">Rust</a></li><li class="chapter-item "><a href="guide/install_flutter.html">Flutter</a><a class="toggle"><div>❱</div></a></li><li><ol class="section"><li class="chapter-item "><a href="guide/flutter_migration.html">Migrating to uniffi-dart</a></li></ol></li><li class="chapter-item "><a href="guide/install_go.html">Go</a></li><li class="chapter-item "><a href="guide/install_python.html">Python</a></li><li class="chapter-item "><a href="guide/install_csharp.html">C#</a></li></ol></li><li class="chapter-item "><a href="guide/testing.html">Testing and development</a></li><li class="chapter-item "><a href="guide/initializing.html">Initializing the SDK</a><a class="toggle"><div>❱</div></a></li><li><ol class="section"><li class="chapter-item "><a href="guide/customizing.html">Customizing the SDK</a></li></ol></li><li class="chapter-item "><a href="guide/get_info.html">Getting the SDK info</a></li><li class="chapter-item "><a href="guide/events.html">Listening to events</a></li><li class="chapter-item "><a href="guide/errors.html">Handling errors</a></li><li class="chapter-item "><a href="guide/logging.html">Adding logging</a></li><li class="chapter-item "><a href="guide/spark_status.html">Spark status</a></li></ol></li><li class="chapter-item "><a href="guide/payments.html">Payment fundamentals</a><a class="toggle"><div>❱</div></a></li><li><ol class="section"><li class="chapter-item "><a href="guide/parse.html">Parsing inputs</a></li><li class="chapter-item "><a href="guide/receive_payment.html">Receiving payments</a></li><li class="chapter-item "><a href="guide/send_payment.html">Sending payments</a></li><li class="chapter-item "><a href="guide/list_payments.html">Listing payments</a></li><li class="chapter-item "><a href="guide/onchain_claims.html">Claiming on-chain deposits</a><a class="toggle"><div>❱</div></a></li><li><ol class="section"><li class="chapter-item "><a href="guide/onchain_deposits.html">Tracking deposits</a></li><li class="chapter-item "><a href="guide/onchain_manual_claims.html">Claiming deposits manually</a></li><li class="chapter-item "><a href="guide/onchain_refunds.html">Refunding deposits</a></li></ol></li></ol></li><li class="chapter-item "><a href="guide/lnurl.html">Using LNURL and Lightning addresses</a><a class="toggle"><div>❱</div></a></li><li><ol class="section"><li class="chapter-item "><a href="guide/lnurl_pay.html">Sending payments using LNURL-Pay/Lightning address</a></li><li class="chapter-item "><a href="guide/contacts.html">Managing contacts</a></li><li class="chapter-item "><a href="guide/receive_lnurl_pay.html">Receiving payments using LNURL-Pay/Lightning address</a><a class="toggle"><div>❱</div></a></li><li><ol class="section"><li class="chapter-item "><a href="guide/lnurl_webhooks.html">Lightning Address payment notifications</a></li></ol></li><li class="chapter-item "><a href="guide/lnurl_withdraw.html">Receiving payments using LNURL-Withdraw</a></li><li class="chapter-item "><a href="guide/lnurl_auth.html">Using LNURL-Auth</a></li></ol></li><li class="chapter-item "><a href="guide/custom_domain.html">Custom Lightning address domain</a></li><li class="chapter-item "><a href="guide/passkey.html">Passkey login</a><a class="toggle"><div>❱</div></a></li><li><ol class="section"><li class="chapter-item "><a href="guide/passkey_setup.html">Setup</a></li><li class="chapter-item "><a href="guide/passkey_onboarding.html">Onboarding</a></li><li class="chapter-item "><a href="guide/passkey_credential_metadata.html">Credential metadata</a></li><li class="chapter-item "><a href="guide/passkey_labels.html">Managing labels</a></li><li class="chapter-item "><a href="guide/passkey_prf_providers.html">PRF providers</a></li></ol></li><li class="chapter-item "><a href="guide/stable_balance.html">Stable balance</a></li><li class="chapter-item "><a href="guide/user_settings.html">User settings</a></li><li class="chapter-item "><a href="guide/messages.html">Signing and verifying messages</a></li><li class="chapter-item "><a href="guide/fiat_currencies.html">Supporting fiat currencies</a></li><li class="chapter-item "><a href="guide/buy_bitcoin.html">Buying Bitcoin</a></li><li class="chapter-item "><a href="guide/cross_chain.html">Send and receive USDC/USDT</a><a class="toggle"><div>❱</div></a></li><li><ol class="section"><li class="chapter-item "><a href="guide/cross_chain_partner_fees.html">Earning fees on USDC/USDT payments</a></li></ol></li><li class="chapter-item "><a href="guide/cash_app.html">Cash App and USDC/USDT</a><a class="toggle"><div>❱</div></a></li><li><ol class="section"><li class="chapter-item "><a href="guide/cash_app_to_usdc_usdt.html">Cash App to USDC/USDT</a></li><li class="chapter-item "><a href="guide/usdc_usdt_to_cash_app.html">USDC/USDT to Cash App</a></li></ol></li><li class="chapter-item "><a href="guide/bridging.html">Bridging USDC/USDT</a></li><li class="chapter-item "><a href="guide/end-user_fees.html">End-user fees</a></li><li class="chapter-item "><a href="guide/tokens.html">Handling tokens</a><a class="toggle"><div>❱</div></a></li><li><ol class="section"><li class="chapter-item "><a href="guide/token_payments.html">Token payments</a><a class="toggle"><div>❱</div></a></li><li><ol class="section"><li class="chapter-item "><a href="guide/batch_send.html">Sending to multiple recipients</a></li></ol></li><li class="chapter-item "><a href="guide/token_conversion.html">Converting tokens</a></li><li class="chapter-item "><a href="guide/issuing_tokens.html">Issuing tokens</a></li><li class="chapter-item "><a href="guide/token_allowances.html">Token allowances</a></li></ol></li><li class="chapter-item "><a href="guide/server_deployments.html">Running on a server</a><a class="toggle"><div>❱</div></a></li><li><ol class="section"><li class="chapter-item "><a href="guide/server_mode.html">Multi-user configuration</a></li><li class="chapter-item "><a href="guide/treasury.html">Treasury configuration</a></li><li class="chapter-item "><a href="guide/client_signing.html">Client signing</a></li><li class="chapter-item "><a href="guide/turnkey.html">Using Turnkey</a></li></ol></li><li class="chapter-item "><a href="guide/advanced.html">Advanced features</a><a class="toggle"><div>❱</div></a></li><li><ol class="section"><li class="chapter-item "><a href="guide/config.html">Custom configuration</a></li><li class="chapter-item "><a href="guide/proxy.html">SOCKS5 proxy</a></li><li class="chapter-item "><a href="guide/optimize.html">Custom leaf optimization</a></li><li class="chapter-item "><a href="guide/htlcs.html">Conditional Payments</a></li><li class="chapter-item "><a href="guide/external_signer.html">Using an External Signer</a></li><li class="chapter-item "><a href="guide/webhooks.html">Managing webhooks</a></li><li class="chapter-item "><a href="guide/recover_funds.html">Recovering funds</a></li></ol></li><li class="chapter-item "><a href="guide/moving_to_production.html">Moving to production</a></li><li class="chapter-item "><a href="guide/reporting_an_issue.html">Reporting an issue</a></li><li class="chapter-item affix "><li class="spacer"></li><li class="chapter-item affix "><li class="part-title">UX Guidelines</li><li class="chapter-item "><a href="guide/uxguide.html">Overview</a></li><li class="chapter-item "><a href="guide/uxguide_login.html">Login &amp; backup</a></li><li class="chapter-item "><a href="guide/uxguide_display.html">Displaying payments</a></li><li class="chapter-item "><a href="guide/uxguide_receive.html">Receiving payments</a></li><li class="chapter-item "><a href="guide/uxguide_send.html">Sending payments</a></li></ol>';
        // Set the current, active page, and reveal it if it's hidden
        let current_page = document.location.href.toString().split("#")[0].split("?")[0];
        if (current_page.endsWith("/")) {
            current_page += "index.html";
        }
        var links = Array.prototype.slice.call(this.querySelectorAll("a"));
        var l = links.length;
        for (var i = 0; i < l; ++i) {
            var link = links[i];
            var href = link.getAttribute("href");
            if (href && !href.startsWith("#") && !/^(?:[a-z+]+:)?\/\//.test(href)) {
                link.href = path_to_root + href;
            }
            // The "index" page is supposed to alias the first chapter in the book.
            if (link.href === current_page || (i === 0 && path_to_root === "" && current_page.endsWith("/index.html"))) {
                link.classList.add("active");
                var parent = link.parentElement;
                if (parent && parent.classList.contains("chapter-item")) {
                    parent.classList.add("expanded");
                }
                while (parent) {
                    if (parent.tagName === "LI" && parent.previousElementSibling) {
                        if (parent.previousElementSibling.classList.contains("chapter-item")) {
                            parent.previousElementSibling.classList.add("expanded");
                        }
                    }
                    parent = parent.parentElement;
                }
            }
        }
        // Track and set sidebar scroll position
        this.addEventListener('click', function(e) {
            if (e.target.tagName === 'A') {
                sessionStorage.setItem('sidebar-scroll', this.scrollTop);
            }
        }, { passive: true });
        var sidebarScrollTop = sessionStorage.getItem('sidebar-scroll');
        sessionStorage.removeItem('sidebar-scroll');
        if (sidebarScrollTop) {
            // preserve sidebar scroll position when navigating via links within sidebar
            this.scrollTop = sidebarScrollTop;
        } else {
            // scroll sidebar to current active section when navigating via "next/previous chapter" buttons
            var activeSection = document.querySelector('#sidebar .active');
            if (activeSection) {
                activeSection.scrollIntoView({ block: 'center' });
            }
        }
        // Toggle buttons
        var sidebarAnchorToggles = document.querySelectorAll('#sidebar a.toggle');
        function toggleSection(ev) {
            ev.currentTarget.parentElement.classList.toggle('expanded');
        }
        Array.from(sidebarAnchorToggles).forEach(function (el) {
            el.addEventListener('click', toggleSection);
        });
    }
}
window.customElements.define("mdbook-sidebar-scrollbox", MDBookSidebarScrollbox);
