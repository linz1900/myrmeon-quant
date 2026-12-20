"""Synthetic report panel. All IPC and navigation stay in the fixture."""
import subprocess

from playwright.sync_api import expect, sync_playwright

from check_personal_scope import BUILD, DESKTOP

ENTRY = """
import {createRoot} from 'react-dom/client';
import {QueryClient, QueryClientProvider} from '@tanstack/react-query';
import {ReportPanel} from './src/pages/research/ReportPanel';
const root=createRoot(document.querySelector("#root"));
const client=new QueryClient();
window.requests=[];
window.show=(taskId,language='en')=>root.render(<QueryClientProvider client={client}>
  <ReportPanel taskId={taskId} language={language} stepMs={60000} onStep={()=>{}} onBack={()=>{}}/>
</QueryClientProvider>);
window.tasks={a:{state:'RUNNING',backtest_service_owned:true},b:{state:'QUEUED',backtest_service_owned:true},
  legacy:{state:'RUNNING',backtest_service_owned:false},unknown:{state:'QUEUED'}};
window.__TAURI_INTERNALS__={invoke:async (name,args)=>{
  if(name==="research_report"){
    if(args.taskId==='other')throw {code:'TASK_NOT_FOUND'};
    return {task:{task_id:args.taskId,task_type:"BACKTEST",...tasks[args.taskId]}};
  }
  if(name==="research_cancel"){
    requests.push(args);
    if(args.taskId==='b')throw {code:'PERMISSION_DENIED'};
    return new Promise(resolve=>window.finish=()=>resolve({task_id:'a',requested:true}));
  }
  throw Error(name);
}};
show('a');
"""


def check(page):
    page.set_default_timeout(5000)
    page.route("**/*", lambda route: route.fulfill(
        content_type="text/html", body='<div id="root"></div>') if route.request.is_navigation_request()
        else route.abort())
    page.goto("https://fixture.invalid/")
    page.add_script_tag(content=subprocess.check_output(
        ["node", "-e", BUILD], cwd=DESKTOP, input=ENTRY.encode()).decode())
    button = lambda name: page.get_by_role("button", name=name, exact=True)
    button("Cancel backtest").click()
    button("Keep running").click()
    assert not page.evaluate("requests.length")
    button("Cancel backtest").click()
    button("Confirm cancellation").click()
    expect(button("Confirm cancellation")).to_be_disabled()
    page.evaluate("show('b','zh')")
    button("取消回测").click()
    page.evaluate("tasks.a={state:'RUNNING',cancel_request:{},backtest_service:'OFFLINE'};finish()")
    button("确认取消").click()
    expect(page.get_by_role("alert")).to_contain_text("PERMISSION_DENIED")
    page.evaluate("show('a')")
    expect(page.get_by_text("Backtest service offline", exact=False)).to_be_visible()
    expect(button("Cancel backtest")).to_have_count(0)
    page.evaluate("tasks.a={state:'SUCCEEDED',cancel_request:{}}")
    expect(page.get_by_text("SUCCEEDED", exact=False)).to_be_visible()
    expect(page.get_by_text("Cancellation requested", exact=False)).to_have_count(0)
    expect(page.get_by_text("Only queued or running", exact=False)).to_be_visible()
    for task in ("legacy", "unknown"):
        page.evaluate("id=>show(id)", task)
        expect(page.get_by_text("Local backtest service ownership", exact=False)).to_be_visible()
        expect(button("Cancel backtest")).to_have_count(0)
    page.evaluate("show('other')")
    expect(page.get_by_role("alert")).to_contain_text("unavailable to this user")
    expect(button("Cancel backtest")).to_have_count(0)
    assert page.evaluate("requests") == [{"taskId":"a"}, {"taskId":"b"}]
    print("PASS explicit cancellation, switched task, denial, offline, completion and ownership gates")


if __name__ == "__main__":
    with sync_playwright() as pw:
        browser = pw.chromium.launch(channel="chrome", headless=True)
        try:
            check(browser.new_page())
        finally:
            browser.close()
