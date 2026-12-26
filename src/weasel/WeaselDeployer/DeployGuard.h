#pragma once
// DeployGuard.h -- 部署互斥 + 维护模式的唯一入口 (2026-11-11)
//
// 设计目标（对应 09-给打包机-部署互斥逻辑梳理与修复方案.md）：
//   1. 全工程只有 ONE 把部署锁：Local\WeaselDeployerMutex。
//   2. 锁只表达「有部署任务在跑」，不再充当「服务是否禁用」的信号。
//   3. 探测只读（OpenMutex + WaitForSingleObject(0)），不创建、不持有。
//   4. RAII：任何 return / 异常 / 崩溃路径都按固定顺序释放锁并恢复服务。
//   5. Local\ 前缀限定当前登录会话，避免多用户 / RDP 跨会话互锁。
//
// 放在 WeaselDeployer/ 目录，由 Configurator.cpp 与 RimeWithWeasel.cpp 共用
// （后者只需 IsDeployInProgress()，可单独 include，不链接 IPC 也可编译：
//   下面的 Client 依赖由宏 DEPLOY_GUARD_PROBE_ONLY 控制）。

#include <windows.h>

#ifndef DEPLOY_GUARD_PROBE_ONLY
#include <WeaselIPC.h>
#include <WeaselIPCData.h>
#endif

namespace weasel {

// 部署任务锁。词典管理窗口用另一把锁，避免开着窗口就把部署挡住。
static const wchar_t* const kDeployMutexName = L"Local\\WeaselDeployerMutex";
static const wchar_t* const kDictMgrMutexName = L"Local\\WeaselDictManagerMutex";

// 只读探测：对象不存在 / 空闲 / abandoned 一律视为「没有部署在跑」。
// 旧实现用 CreateMutex(NULL, TRUE, ...) + ERROR_ALREADY_EXISTS，有三个副作用：
//   a) 探测本身会创建具名对象并夺取所有权；
//   b) 只要任何进程还留着句柄（进程卡住 / 句柄被继承 / 泄漏），对象就一直存在；
//   c) 于是 Initialize() 把 m_disabled 永久置 true，所有 process_key 被丢弃。
inline bool IsDeployInProgress() {
  HANDLE h = ::OpenMutexW(SYNCHRONIZE, FALSE, kDeployMutexName);
  if (!h) {
    return false;  // ERROR_FILE_NOT_FOUND：没有部署器，也没有残留对象
  }
  const DWORD r = ::WaitForSingleObject(h, 0);
  ::CloseHandle(h);
  // WAIT_OBJECT_0  = 对象存在但没被持有（空闲），不该禁用服务
  // WAIT_ABANDONED = 上一个部署器崩了，锁被遗弃，更不该禁用服务
  // WAIT_TIMEOUT   = 确实还被持有 = 部署进行中
  return r == WAIT_TIMEOUT;
}

#ifndef DEPLOY_GUARD_PROBE_ONLY

class DeployGuard {
 public:
  enum Result {
    kOk = 0,        // 拿到锁，已进入维护模式
    kBusy = 2,      // 超时：另一个部署在跑
    kNoMutex = 3,   // CreateMutex / Wait 失败
  };

  // wait_ms：抢锁等待上限。首次全量编译词典可能数分钟，这里是「等待别人」的
  // 超时，不是自己执行的超时；30s 足够覆盖正常排队且不会假死。
  explicit DeployGuard(DWORD wait_ms = 30000,
                       const wchar_t* mutex_name = kDeployMutexName)
      : mutex_(NULL),
        owned_(false),
        maintenance_(false),
        abandoned_(false),
        result_(kNoMutex) {
    // bInitialOwner=FALSE：不自动持有，避免 CreateMutex 的隐式所有权副作用。
    mutex_ = ::CreateMutexW(NULL, FALSE, mutex_name);
    if (!mutex_) {
      return;
    }
    const DWORD r = ::WaitForSingleObject(mutex_, wait_ms);
    if (r == WAIT_TIMEOUT) {
      result_ = kBusy;
      return;
    }
    if (r == WAIT_ABANDONED) {
      // 调用线程仍然获得所有权，可以继续；但必须让调用方记录「上次部署异常退出」。
      abandoned_ = true;
    } else if (r != WAIT_OBJECT_0) {
      return;
    }
    owned_ = true;
    result_ = kOk;

    // 进入维护模式（Server 侧 Finalize() + m_disabled=true）。
    // Client 是轻量对象，Connect() 失败说明服务没起来，此时无需恢复。
    if (client_.Connect()) {
      client_.StartMaintenance();
      maintenance_ = true;
    }
  }

  ~DeployGuard() {
    // 顺序是硬约定：必须先释放锁，再 EndMaintenance()。
    // Server 的 Initialize() 会探测这把锁；锁还在就会把自己重新禁用，
    // 于是「部署成功但打字失效」。旧代码靠手写注释维持这个顺序，太脆。
    if (owned_) {
      ::ReleaseMutex(mutex_);
      owned_ = false;
    }
    if (mutex_) {
      ::CloseHandle(mutex_);
      mutex_ = NULL;
    }
    if (maintenance_) {
      if (client_.Connect()) {
        client_.EndMaintenance();
      }
      maintenance_ = false;
    }
  }

  Result result() const { return result_; }
  bool ok() const { return result_ == kOk; }
  bool abandoned() const { return abandoned_; }

 private:
  DeployGuard(const DeployGuard&);
  DeployGuard& operator=(const DeployGuard&);

  HANDLE mutex_;
  bool owned_;
  bool maintenance_;
  bool abandoned_;
  Result result_;
  Client client_;
};

#endif  // DEPLOY_GUARD_PROBE_ONLY

}  // namespace weasel
